//! Cliente del daemon: operaciones de control y conexión de attach por sesión.

use std::collections::BTreeMap;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use roostly_core::Paths;
use roostly_protocol::{
    AgentEvent, AttachResult, AttentionState, ClientMsg, ErrorCode, Frame, FrameKind,
    PROTOCOL_VERSION, ServerMsg, SessionMeta, decode_output, encode_input, read_frame, write_frame,
};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct CreateOptions {
    pub shell: String,
    pub cwd: Option<PathBuf>,
    pub inherit_cwd_from: Option<Uuid>,
    pub rows: u16,
    pub cols: u16,
    pub label: String,
}

#[derive(Debug)]
pub enum PaneEvent {
    Output(Vec<u8>),
    Resized { rows: u16, cols: u16 },
    Exited { code: Option<i32> },
    Agent(AgentEvent),
    Attention(Option<AttentionState>),
    Closed,
}

pub struct AttachClient {
    pub attach: AttachResult,
    pub events: Receiver<PaneEvent>,
    writer: Mutex<UnixStream>,
}

impl AttachClient {
    pub fn input(&self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let session = self.attach.session;
        for chunk in bytes.chunks(64 * 1024) {
            let payload = encode_input(session, chunk)?;
            let mut writer = self.writer.lock().unwrap();
            write_frame(&mut *writer, FrameKind::Input, &payload)?;
        }
        Ok(())
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        let message = ClientMsg::Resize {
            session: self.attach.session,
            rows,
            cols,
        };
        send_msg(&mut self.writer.lock().unwrap(), &message)
    }

    pub fn dismiss_attention(&self, attention_id: Uuid) -> Result<()> {
        let message = ClientMsg::DismissAttention {
            session: self.attach.session,
            attention_id,
        };
        send_msg(&mut self.writer.lock().unwrap(), &message)
    }

    pub fn set_label(&self, label: &str) -> Result<()> {
        let message = ClientMsg::SetSessionLabel {
            session: self.attach.session,
            label: label.to_owned(),
        };
        send_msg(&mut self.writer.lock().unwrap(), &message)
    }
}

impl Drop for AttachClient {
    fn drop(&mut self) {
        if let Ok(writer) = self.writer.lock() {
            let _ = writer.shutdown(Shutdown::Both);
        }
    }
}

/// Se asegura de que hay un daemon escuchando. Si no, lanza este mismo binario
/// con `--termd` en una sesión nueva.
pub fn ensure_daemon(paths: &Paths) -> Result<()> {
    paths.ensure()?;
    std::fs::create_dir_all(paths.logs_dir())?;

    let mut replace_incompatible = false;
    if let Ok(mut stream) = UnixStream::connect(paths.socket_path()) {
        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
        if send_msg(
            &mut stream,
            &ClientMsg::Hello {
                proto: PROTOCOL_VERSION,
                client: format!("roostly-gui/{}", env!("CARGO_PKG_VERSION")),
            },
        )
        .is_ok()
        {
            match recv_msg(&mut stream) {
                Ok(ServerMsg::Welcome { proto, .. }) if proto == PROTOCOL_VERSION => {
                    return Ok(());
                }
                _ => replace_incompatible = true,
            }
        } else {
            replace_incompatible = true;
        }
    }

    if replace_incompatible {
        // Un daemon de otra versión sigue vivo: se le pide un cierre ordenado
        // (guarda snapshots) y se espera a que libere el socket.
        let _ = shutdown(paths);
        thread::sleep(Duration::from_millis(500));
    }

    let executable = std::env::current_exe().context("no se pudo resolver el ejecutable")?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.logs_dir().join("termd.log"))
        .context("no se pudo abrir el log del daemon")?;

    let mut command = Command::new(executable);
    command
        .arg("--termd")
        .env("ROOSTLY_STATE_DIR", &paths.state_dir)
        .env("ROOSTLY_RUNTIME_DIR", &paths.runtime_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);

    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    let mut child = command.spawn().context("no se pudo lanzar termd")?;
    // El daemon es independiente (setsid), pero seguimos siendo su padre:
    // un hilo lo espera para que no quede como zombi si se reinicia.
    let _ = thread::Builder::new()
        .name("termd-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });

    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if UnixStream::connect(paths.socket_path()).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    bail!("termd no abrió el socket a tiempo")
}

pub fn list_sessions(paths: &Paths) -> Result<(Vec<SessionMeta>, Vec<SessionMeta>)> {
    let mut stream = connect_control(paths)?;
    send_msg(&mut stream, &ClientMsg::ListSessions)?;
    loop {
        match recv_msg(&mut stream)? {
            ServerMsg::SessionList { sessions, saved } => return Ok((sessions, saved)),
            ServerMsg::Error { message, .. } => bail!("termd: {message}"),
            _ => {}
        }
    }
}

pub fn create_session(paths: &Paths, options: CreateOptions) -> Result<SessionMeta> {
    let mut stream = connect_control(paths)?;
    let env: BTreeMap<String, String> = std::env::vars().collect();
    send_msg(
        &mut stream,
        &ClientMsg::CreateSession {
            request_id: 1,
            shell: options.shell,
            cwd: options.cwd,
            inherit_cwd_from: options.inherit_cwd_from,
            env,
            rows: options.rows,
            cols: options.cols,
            label: options.label,
        },
    )?;

    loop {
        match recv_msg(&mut stream)? {
            ServerMsg::Created {
                request_id: 1,
                meta,
            } => return Ok(meta),
            ServerMsg::Error {
                request_id: Some(1),
                code,
                message,
            } => {
                if code == ErrorCode::SpawnFailed {
                    bail!("no se pudo crear la sesión: {message}");
                }
                bail!("termd: {message}");
            }
            _ => {}
        }
    }
}

pub fn kill_session(paths: &Paths, session: Uuid) -> Result<()> {
    let mut stream = connect_control(paths)?;
    send_msg(&mut stream, &ClientMsg::Kill { session })?;
    // El daemon procesa el Kill en el mismo hilo de la conexión; un pequeño
    // margen evita cerrar antes de que lo lea.
    thread::sleep(Duration::from_millis(30));
    Ok(())
}

pub fn send_agent_event(paths: &Paths, event: AgentEvent) -> Result<()> {
    let mut stream = connect_control(paths)?;
    send_msg(&mut stream, &ClientMsg::AgentEvent { event })?;
    thread::sleep(Duration::from_millis(20));
    Ok(())
}

pub fn set_session_label(paths: &Paths, session: Uuid, label: &str) -> Result<()> {
    let mut stream = connect_control(paths)?;
    send_msg(
        &mut stream,
        &ClientMsg::SetSessionLabel {
            session,
            label: label.to_owned(),
        },
    )?;
    thread::sleep(Duration::from_millis(10));
    Ok(())
}

pub fn set_known_sessions(paths: &Paths, ids: &[Uuid]) -> Result<()> {
    let mut stream = connect_control(paths)?;
    send_msg(
        &mut stream,
        &ClientMsg::SetKnownSessions { ids: ids.to_vec() },
    )?;
    thread::sleep(Duration::from_millis(10));
    Ok(())
}

pub fn shutdown(paths: &Paths) -> Result<()> {
    // Sin Hello: debe funcionar también con un daemon de protocolo anterior.
    let mut stream = UnixStream::connect(paths.socket_path())
        .with_context(|| format!("no se pudo conectar a {}", paths.socket_path().display()))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    send_msg(&mut stream, &ClientMsg::Shutdown)?;
    thread::sleep(Duration::from_millis(30));
    Ok(())
}

pub type Wake = Arc<dyn Fn() + Send + Sync>;

pub fn attach(paths: &Paths, session: Uuid) -> Result<AttachClient> {
    attach_with_wake(paths, session, None)
}

pub fn attach_with_wake(paths: &Paths, session: Uuid, wake: Option<Wake>) -> Result<AttachClient> {
    let mut stream = connect_control(paths)?;
    send_msg(&mut stream, &ClientMsg::Attach { session })?;
    let attach = read_attach_result(&mut stream)?;

    stream.set_read_timeout(None)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let writer = stream.try_clone()?;
    let (tx, rx) = mpsc::channel();

    thread::Builder::new()
        .name("termd-attach".into())
        .spawn(move || read_events(stream, tx, wake))
        .context("no se pudo crear el hilo de attach")?;

    Ok(AttachClient {
        attach,
        events: rx,
        writer: Mutex::new(writer),
    })
}

fn connect_control(paths: &Paths) -> Result<UnixStream> {
    let mut stream = UnixStream::connect(paths.socket_path())
        .with_context(|| format!("no se pudo conectar a {}", paths.socket_path().display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    send_msg(
        &mut stream,
        &ClientMsg::Hello {
            proto: PROTOCOL_VERSION,
            client: format!("roostly-gui/{}", env!("CARGO_PKG_VERSION")),
        },
    )?;
    match recv_msg(&mut stream)? {
        ServerMsg::Welcome { proto, .. } if proto == PROTOCOL_VERSION => Ok(stream),
        ServerMsg::Welcome { proto, .. } => {
            bail!("protocolo incompatible: daemon {proto}, app {PROTOCOL_VERSION}")
        }
        ServerMsg::Error { message, .. } => bail!("termd: {message}"),
        other => bail!("respuesta inesperada del daemon: {other:?}"),
    }
}

fn send_msg(stream: &mut UnixStream, message: &ClientMsg) -> Result<()> {
    let payload = serde_json::to_vec(message)?;
    write_frame(stream, FrameKind::Control, &payload)?;
    Ok(())
}

fn recv_msg(stream: &mut UnixStream) -> Result<ServerMsg> {
    let Some(frame) = read_frame(stream)? else {
        bail!("el daemon cerró la conexión");
    };
    if frame.kind != FrameKind::Control {
        bail!("frame inesperado del daemon: {:?}", frame.kind);
    }
    Ok(serde_json::from_slice(&frame.payload)?)
}

fn read_attach_result(stream: &mut UnixStream) -> Result<AttachResult> {
    loop {
        let Some(frame) = read_frame(stream)? else {
            bail!("el daemon cerró antes de enviar AttachResult");
        };
        match frame.kind {
            FrameKind::AttachResult => {
                return Ok(roostly_protocol::decode_attach_result(&frame.payload)?);
            }
            FrameKind::Control => {
                let message: ServerMsg = serde_json::from_slice(&frame.payload)?;
                match message {
                    ServerMsg::Error {
                        code: ErrorCode::NotFound,
                        ..
                    } => bail!("sesión no encontrada"),
                    ServerMsg::Error { message, .. } => bail!("termd: {message}"),
                    _ => {}
                }
            }
            other => bail!("se esperaba AttachResult, llegó {other:?}"),
        }
    }
}

fn read_events(mut stream: UnixStream, tx: Sender<PaneEvent>, wake: Option<Wake>) {
    loop {
        let frame: Frame = match read_frame(&mut stream) {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                let _ = tx.send(PaneEvent::Closed);
                break;
            }
            Err(_) => {
                let _ = tx.send(PaneEvent::Closed);
                break;
            }
        };

        let failed = match frame.kind {
            FrameKind::Output => match decode_output(&frame.payload) {
                Ok((_, _, bytes)) => tx.send(PaneEvent::Output(bytes)).is_err(),
                Err(_) => false,
            },
            FrameKind::Control => {
                let event = match serde_json::from_slice::<ServerMsg>(&frame.payload) {
                    Ok(ServerMsg::Resized { rows, cols, .. }) => {
                        Some(PaneEvent::Resized { rows, cols })
                    }
                    Ok(ServerMsg::Exited { code, .. }) => Some(PaneEvent::Exited { code }),
                    Ok(ServerMsg::AgentEvent { event }) => Some(PaneEvent::Agent(event)),
                    Ok(ServerMsg::AttentionUpdated { state, .. }) => {
                        Some(PaneEvent::Attention(state))
                    }
                    Ok(ServerMsg::Error { message, .. }) => {
                        eprintln!("termd: {message}");
                        None
                    }
                    _ => None,
                };
                match event {
                    Some(event) => tx.send(event).is_err(),
                    None => false,
                }
            }
            _ => false,
        };

        if let Some(wake) = &wake {
            wake();
        }
        if failed {
            break;
        }
    }
}
