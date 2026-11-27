//! Sesión del daemon: PTY, parser autoritativo, journal y persistencia.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use roostly_core::Paths;
use roostly_core::config::{JOURNAL_CAP_BYTES, SCROLLBACK_LINES};
use roostly_protocol::{
    ActivityState, AgentEvent, AgentEventKind, AttachResult, AttentionKind, AttentionState, Frame,
    FrameKind, JournalEvent, JournalEventKind, ServerMsg, SessionMeta, SessionStatus, UsageRecord,
    encode_attach_result, encode_output,
};
use uuid::Uuid;
use vt100::Parser;

pub struct ClientTx {
    pub conn_id: u64,
    pub tx: Sender<Frame>,
}

/// Datos necesarios para crear una sesión nueva.
pub struct SpawnSpec {
    pub id: Uuid,
    pub shell: String,
    pub cwd: Option<PathBuf>,
    pub rows: u16,
    pub cols: u16,
    pub env: std::collections::BTreeMap<String, String>,
    pub label: String,
}

struct SessionState {
    parser: Parser,
    rows: u16,
    cols: u16,
    base: String,
    base_rows: u16,
    base_cols: u16,
    base_seq: u64,
    journal: VecDeque<JournalEvent>,
    journal_bytes: usize,
    seq: u64,
}

pub struct Session {
    pub id: Uuid,
    pub shell: String,
    pub meta: Mutex<SessionMeta>,
    state: Mutex<SessionState>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer_tx: Sender<Vec<u8>>,
    clients: Mutex<Vec<ClientTx>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    paths: Paths,
    attention: Mutex<Option<AttentionState>>,
    activity: Mutex<Option<ActivityState>>,
    seen_events: Mutex<VecDeque<Uuid>>,
    event_times: Mutex<VecDeque<Instant>>,
    closed: AtomicBool,
}

impl Session {
    pub fn spawn(spec: SpawnSpec, paths: &Paths) -> Result<Arc<Self>> {
        let SpawnSpec {
            id,
            shell,
            cwd,
            rows,
            cols,
            env,
            label,
        } = spec;
        let rows = rows.max(1);
        let cols = cols.max(1);
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("openpty")?;

        let mut command = CommandBuilder::new(&shell);
        for (key, value) in env {
            command.env(key, value);
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "roostly");
        command.env("ROOSTLY_SESSION_ID", id.to_string());
        command.env("ROOSTLY_SOCKET", paths.socket_path());
        command.env("ROOSTLY_STATE_DIR", &paths.state_dir);
        command.env("ROOSTLY_VERSION", env!("CARGO_PKG_VERSION"));
        command.env("ROOSTLY_SESSION_LABEL", &label);
        if let Some(cwd) = cwd.as_deref()
            && cwd.is_dir()
        {
            command.cwd(cwd);
        }

        let portable_pty::PtyPair { slave, master } = pair;
        let child = slave
            .spawn_command(command)
            .with_context(|| format!("spawn {shell}"))?;
        drop(slave);

        let mut reader = master.try_clone_reader().context("pty reader")?;
        let mut writer = master.take_writer().context("pty writer")?;

        let parser = Parser::new(nonzero(rows), nonzero(cols), SCROLLBACK_LINES);
        let base = parser.screen().state_formatted();
        let pid = child.process_id().unwrap_or(0);
        let cwd = cwd.unwrap_or_else(home_dir);
        let now = unix_now();
        let meta = SessionMeta {
            id,
            pid,
            shell: shell.clone(),
            cwd,
            rows,
            cols,
            created_at: now,
            updated_at: now,
            state: SessionStatus::Running,
            label,
        };

        let (writer_tx, writer_rx) = mpsc::channel::<Vec<u8>>();
        thread::Builder::new()
            .name("termd-writer".into())
            .spawn(move || {
                while let Ok(bytes) = writer_rx.recv() {
                    if writer.write_all(&bytes).is_err() {
                        break;
                    }
                    let _ = writer.flush();
                }
            })
            .context("writer thread")?;

        let session = Arc::new(Self {
            id,
            shell,
            meta: Mutex::new(meta),
            state: Mutex::new(SessionState {
                parser,
                rows,
                cols,
                base,
                base_rows: rows,
                base_cols: cols,
                base_seq: 0,
                journal: VecDeque::new(),
                journal_bytes: 0,
                seq: 0,
            }),
            master: Mutex::new(master),
            writer_tx,
            clients: Mutex::new(Vec::new()),
            child: Mutex::new(child),
            paths: paths.clone(),
            attention: Mutex::new(None),
            activity: Mutex::new(None),
            seen_events: Mutex::new(VecDeque::new()),
            event_times: Mutex::new(VecDeque::new()),
            closed: AtomicBool::new(false),
        });

        session.snapshot();

        let reader_session = Arc::clone(&session);
        thread::Builder::new()
            .name("termd-reader".into())
            .spawn(move || {
                let mut buffer = [0_u8; 32 * 1024];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => {
                            reader_session.on_exit();
                            break;
                        }
                        Ok(count) => reader_session.on_output(&buffer[..count]),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            reader_session.on_exit();
                            break;
                        }
                    }
                }
            })
            .context("reader thread")?;

        Ok(session)
    }

    pub fn meta(&self) -> SessionMeta {
        self.meta.lock().unwrap().clone()
    }

    pub fn input(&self, bytes: &[u8]) {
        let _ = self.writer_tx.send(bytes.to_vec());
    }

    pub fn set_label(&self, label: &str) {
        let label = label.chars().take(60).collect::<String>();
        if let Ok(mut meta) = self.meta.lock() {
            meta.label = label;
            meta.updated_at = unix_now();
        }
        self.snapshot();
    }

    pub fn dismiss_attention(&self, attention_id: Uuid) {
        let mut attention = self.attention.lock().unwrap();
        if attention
            .as_ref()
            .is_some_and(|state| state.event.attention_id == attention_id)
        {
            *attention = None;
            drop(attention);
            self.broadcast_attention(None);
        }
    }

    pub fn handle_agent_event(&self, event: AgentEvent) -> std::result::Result<(), String> {
        if event.session != self.id {
            return Err("event session does not match".into());
        }
        {
            let mut times = self.event_times.lock().unwrap();
            let now = Instant::now();
            while times
                .front()
                .is_some_and(|instant| now.duration_since(*instant) > Duration::from_secs(60))
            {
                times.pop_front();
            }
            if times.len() >= 20 {
                return Err("rate limit: more than 20 events per minute".into());
            }
            times.push_back(now);
        }
        {
            let mut seen = self.seen_events.lock().unwrap();
            if seen.contains(&event.event_id) {
                return Ok(());
            }
            seen.push_back(event.event_id);
            if seen.len() > 256 {
                seen.pop_front();
            }
        }

        match &event.kind {
            AgentEventKind::Attention(attention) => {
                let mut message = attention
                    .message
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(200)
                    .collect::<String>();
                if message.trim().is_empty() {
                    message = "Agent needs attention".into();
                }
                let state = AttentionState {
                    event: roostly_protocol::AttentionEvent {
                        message,
                        ..attention.clone()
                    },
                    session: self.id,
                    since: if event.timestamp > 0 {
                        event.timestamp
                    } else {
                        unix_now()
                    },
                };
                *self.attention.lock().unwrap() = Some(state.clone());
                self.broadcast_attention(Some(state));
            }
            AgentEventKind::AttentionClear { attention_id } => {
                let mut attention = self.attention.lock().unwrap();
                let clear = match (attention.as_ref(), attention_id) {
                    (None, _) => false,
                    (Some(_), None) => true,
                    (Some(state), Some(id)) => state.event.attention_id == *id,
                };
                if clear {
                    *attention = None;
                    drop(attention);
                    self.broadcast_attention(None);
                }
            }
            AgentEventKind::Activity { state } => {
                *self.activity.lock().unwrap() = Some(*state);
                if matches!(state, ActivityState::Working) {
                    let mut attention = self.attention.lock().unwrap();
                    let stale = attention.as_ref().is_some_and(|state| {
                        matches!(state.event.kind, AttentionKind::Done | AttentionKind::Error)
                    });
                    if stale {
                        *attention = None;
                        drop(attention);
                        self.broadcast_attention(None);
                    }
                }
                self.broadcast_message_locked(&ServerMsg::AgentEvent {
                    event: event.clone(),
                });
            }
            AgentEventKind::Usage(usage) => {
                let record = UsageRecord {
                    id: event.event_id,
                    timestamp: if event.timestamp > 0 {
                        event.timestamp
                    } else {
                        unix_now()
                    },
                    session: self.id,
                    label: self.meta.lock().unwrap().label.clone(),
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    model: usage.model.clone(),
                    source: event.source.name.clone(),
                };
                append_usage(&self.paths, &record);
                self.broadcast_message_locked(&ServerMsg::AgentEvent { event });
            }
        }
        Ok(())
    }

    fn broadcast_attention(&self, state: Option<AttentionState>) {
        self.broadcast_message_locked(&ServerMsg::AttentionUpdated {
            session: self.id,
            state,
        });
    }

    fn on_output(&self, bytes: &[u8]) {
        if bytes.is_empty() || self.closed.load(Ordering::Relaxed) {
            return;
        }

        let mut state = self.state.lock().unwrap();
        state.parser.process(bytes);
        state.seq += 1;
        let seq = state.seq;
        state.journal_bytes += bytes.len() + 16;
        state.journal.push_back(JournalEvent {
            seq,
            kind: JournalEventKind::Output(bytes.to_vec()),
        });

        if state.journal_bytes > JOURNAL_CAP_BYTES {
            state.base = state.parser.screen().state_formatted();
            state.base_rows = state.rows;
            state.base_cols = state.cols;
            state.base_seq = state.seq;
            state.journal.clear();
            state.journal_bytes = 0;
        }

        if let Ok(payload) = encode_output(self.id, seq, bytes) {
            self.broadcast_locked(&Frame {
                kind: FrameKind::Output,
                payload,
            });
        }
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        let rows = rows.max(1);
        let cols = cols.max(1);
        if self.closed.load(Ordering::Relaxed) {
            return Ok(());
        }

        {
            let mut state = self.state.lock().unwrap();
            if state.rows == rows && state.cols == cols {
                return Ok(());
            }
            state.parser.set_size(nonzero(rows), nonzero(cols));
            state.rows = rows;
            state.cols = cols;
            state.seq += 1;
            let seq = state.seq;
            state.journal.push_back(JournalEvent {
                seq,
                kind: JournalEventKind::Resize { rows, cols },
            });

            let message = ServerMsg::Resized {
                session: self.id,
                rows,
                cols,
                seq,
            };
            self.broadcast_message_locked(&message);
        }

        if let Ok(master) = self.master.lock() {
            let _ = master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        }

        if let Ok(mut meta) = self.meta.lock() {
            meta.rows = rows;
            meta.cols = cols;
            meta.updated_at = unix_now();
        }

        self.snapshot();
        Ok(())
    }

    pub fn attach(&self, conn_id: u64, tx: Sender<Frame>) -> Result<()> {
        let state = self.state.lock().unwrap();
        let attention = self.attention.lock().unwrap().clone();
        let result = AttachResult {
            session: self.id,
            end_seq: state.seq,
            rows: state.rows,
            cols: state.cols,
            base_rows: state.base_rows,
            base_cols: state.base_cols,
            base: state.base.clone(),
            events: state.journal.iter().cloned().collect(),
            label: self.meta.lock().unwrap().label.clone(),
            attention,
        };
        let payload = encode_attach_result(&result)?;
        let frame = Frame {
            kind: FrameKind::AttachResult,
            payload,
        };
        if tx.send(frame).is_err() {
            return Ok(());
        }
        let mut clients = self.clients.lock().unwrap();
        clients.retain(|client| client.conn_id != conn_id);
        clients.push(ClientTx { conn_id, tx });
        Ok(())
    }

    pub fn detach(&self, conn_id: u64) {
        if let Ok(mut clients) = self.clients.lock() {
            clients.retain(|client| client.conn_id != conn_id);
        }
    }

    pub fn snapshot(&self) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        let (screen, mut meta) = {
            let state = self.state.lock().unwrap();
            (
                state.parser.screen().state_formatted(),
                self.meta.lock().unwrap().clone(),
            )
        };

        if let Some(cwd) = process_cwd(meta.pid) {
            meta.cwd = cwd;
        }
        meta.updated_at = unix_now();

        let dir = self.session_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(bytes) = serde_json::to_vec_pretty(&meta) {
            let _ = write_atomic(&dir.join("meta.json"), &bytes);
        }
        let _ = write_atomic(&dir.join("screen.vt"), screen.as_bytes());

        if let Ok(mut current) = self.meta.lock() {
            current.cwd = meta.cwd;
            current.updated_at = meta.updated_at;
        }
    }

    pub fn kill(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let pid = self.meta.lock().map(|meta| meta.pid).unwrap_or(0);
        if pid > 0 {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGHUP);
            }
            thread::sleep(Duration::from_millis(80));
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(self.session_dir());
    }

    fn on_exit(&self) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        let code = self
            .child
            .lock()
            .ok()
            .and_then(|mut child| child.try_wait().ok().flatten())
            .map(|status| status.exit_code() as i32);

        {
            if let Ok(mut meta) = self.meta.lock() {
                meta.state = SessionStatus::Exited { code };
                meta.updated_at = unix_now();
            }
        }
        {
            let _state = self.state.lock().unwrap();
            self.broadcast_message_locked(&ServerMsg::Exited {
                session: self.id,
                code,
            });
        }
        self.snapshot();
    }

    fn broadcast_locked(&self, frame: &Frame) {
        if let Ok(clients) = self.clients.lock() {
            for client in clients.iter() {
                let _ = client.tx.send(frame.clone());
            }
        }
    }

    fn broadcast_message_locked(&self, message: &ServerMsg) {
        if let Ok(payload) = serde_json::to_vec(message) {
            self.broadcast_locked(&Frame {
                kind: FrameKind::Control,
                payload,
            });
        }
    }

    fn session_dir(&self) -> PathBuf {
        self.paths.sessions_dir().join(self.id.to_string())
    }
}

fn nonzero(value: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(value.max(1)).unwrap()
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn process_cwd(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{unique}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    if let Ok(file) = std::fs::File::open(&tmp) {
        let _ = file.sync_all();
    }
    std::fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent()
        && let Ok(dir) = std::fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn append_usage(paths: &Paths, record: &UsageRecord) {
    let dir = paths.usage_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("events.jsonl");
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    if let Ok(json) = serde_json::to_string(record) {
        use std::io::Write as _;
        let _ = writeln!(file, "{json}");
        let _ = file.flush();
    }
}
