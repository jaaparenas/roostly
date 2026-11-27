//! Servidor Unix del daemon: conexiones, control y ciclo de vida de sesiones.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use fs2::FileExt;
use roostly_core::Paths;
use roostly_core::config::ORPHAN_GRACE_SECS;
use roostly_protocol::{
    ClientMsg, ErrorCode, Frame, FrameKind, PROTOCOL_VERSION, ServerMsg, SessionMeta, decode_input,
    read_frame, write_frame,
};
use uuid::Uuid;

use crate::session::{Session, SpawnSpec, home_dir, process_cwd};

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

pub struct ServerState {
    pub paths: Paths,
    sessions: Mutex<HashMap<Uuid, Arc<Session>>>,
    saved: Mutex<HashMap<Uuid, SessionMeta>>,
    orphans: Mutex<HashMap<Uuid, Instant>>,
    next_conn: AtomicU64,
    stop: AtomicBool,
}

pub fn run_daemon(foreground: bool) -> Result<()> {
    run_daemon_at(Paths::from_env(), foreground)
}

pub fn run_daemon_at(paths: Paths, foreground: bool) -> Result<()> {
    paths.ensure()?;
    std::fs::create_dir_all(paths.logs_dir())?;

    let lock_path = paths.runtime_dir.join("termd.lock");
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .context("no se pudo abrir el lock del daemon")?;
    if lock_file.try_lock_exclusive().is_err() {
        // Ya hay un daemon. El cliente conectará con él.
        return Ok(());
    }

    let socket_path = paths.socket_path();
    if socket_path.exists() {
        std::fs::remove_file(&socket_path).ok();
    }
    let listener = UnixListener::bind(&socket_path).context("no se pudo abrir el socket")?;
    listener.set_nonblocking(true)?;
    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600)).ok();
    std::fs::write(paths.pid_file(), std::process::id().to_string()).ok();

    let state = Arc::new(ServerState {
        paths: paths.clone(),
        sessions: Mutex::new(HashMap::new()),
        saved: Mutex::new(load_saved(&paths)),
        orphans: Mutex::new(HashMap::new()),
        next_conn: AtomicU64::new(1),
        stop: AtomicBool::new(false),
    });

    eprintln!(
        "termd {} escuchando en {} ({})",
        env!("CARGO_PKG_VERSION"),
        socket_path.display(),
        if foreground { "foreground" } else { "daemon" }
    );

    install_signal_handlers();
    spawn_maintenance(&state);

    while !state.stop.load(Ordering::Relaxed) {
        if SIGNAL_STOP.load(Ordering::SeqCst) {
            state.stop.store(true, Ordering::SeqCst);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let state = Arc::clone(&state);
                let _ = thread::Builder::new()
                    .name("termd-conn".into())
                    .spawn(move || handle_connection(state, stream));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(error) => {
                eprintln!("termd: accept: {error}");
                thread::sleep(Duration::from_millis(200));
            }
        }
    }

    for session in state.sessions.lock().unwrap().values() {
        session.snapshot();
    }
    std::fs::remove_file(&socket_path).ok();
    std::fs::remove_file(paths.pid_file()).ok();
    eprintln!("termd: cerrado");
    Ok(())
}

fn spawn_maintenance(state: &Arc<ServerState>) {
    let state = Arc::clone(state);
    let _ = thread::Builder::new()
        .name("termd-maintenance".into())
        .spawn(move || {
            while !state.stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_secs(5));
                let sessions: Vec<Arc<Session>> =
                    state.sessions.lock().unwrap().values().cloned().collect();
                for session in sessions {
                    session.snapshot();
                }

                let expired: Vec<Uuid> = {
                    let orphans = state.orphans.lock().unwrap();
                    orphans
                        .iter()
                        .filter(|(_, since)| since.elapsed().as_secs() >= ORPHAN_GRACE_SECS)
                        .map(|(id, _)| *id)
                        .collect()
                };
                for id in expired {
                    if let Some(session) = state.sessions.lock().unwrap().remove(&id) {
                        eprintln!("termd: matando sesión huérfana {id}");
                        session.kill();
                    }
                    state.saved.lock().unwrap().remove(&id);
                    state.orphans.lock().unwrap().remove(&id);
                }
            }
        });
}

fn handle_connection(state: Arc<ServerState>, stream: UnixStream) {
    if let Some(uid) = peer_uid(&stream)
        && uid != unsafe { libc::geteuid() }
    {
        eprintln!("termd: conexión rechazada (uid {uid})");
        return;
    }

    let Ok(writer_stream) = stream.try_clone() else {
        return;
    };
    let (tx, rx) = mpsc::channel::<Frame>();
    let _ = thread::Builder::new()
        .name("termd-conn-writer".into())
        .spawn(move || writer_loop(writer_stream, rx));

    let conn_id = state.next_conn.fetch_add(1, Ordering::Relaxed);
    let mut stream = stream;
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    stream.set_read_timeout(None).ok();

    loop {
        let frame = match read_frame(&mut stream) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(_) => break,
        };

        match frame.kind {
            FrameKind::Control => {
                let message: ClientMsg = match serde_json::from_slice(&frame.payload) {
                    Ok(message) => message,
                    Err(error) => {
                        eprintln!("termd: control inválido: {error}");
                        break;
                    }
                };
                if !handle_control(&state, conn_id, &tx, message) {
                    break;
                }
            }
            FrameKind::Input => {
                if let Ok((session_id, bytes)) = decode_input(&frame.payload)
                    && let Some(session) = state.sessions.lock().unwrap().get(&session_id).cloned()
                {
                    session.input(&bytes);
                }
            }
            _ => {}
        }
    }

    for session in state.sessions.lock().unwrap().values() {
        session.detach(conn_id);
    }
}

fn handle_control(
    state: &Arc<ServerState>,
    conn_id: u64,
    tx: &Sender<Frame>,
    message: ClientMsg,
) -> bool {
    match message {
        ClientMsg::Hello { proto, .. } => {
            if proto != PROTOCOL_VERSION {
                send_error(
                    tx,
                    None,
                    ErrorCode::Incompatible,
                    format!("protocolo {proto}, esperado {PROTOCOL_VERSION}"),
                );
                return false;
            }
            send_msg(
                tx,
                &ServerMsg::Welcome {
                    proto: PROTOCOL_VERSION,
                    daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
                    pid: std::process::id(),
                },
            );
        }
        ClientMsg::ListSessions => {
            let live: Vec<SessionMeta> = state
                .sessions
                .lock()
                .unwrap()
                .values()
                .map(|session| session.meta())
                .collect();
            let live_ids: HashSet<Uuid> = live.iter().map(|meta| meta.id).collect();
            let saved: Vec<SessionMeta> = state
                .saved
                .lock()
                .unwrap()
                .values()
                .filter(|meta| !live_ids.contains(&meta.id))
                .cloned()
                .collect();
            send_msg(
                tx,
                &ServerMsg::SessionList {
                    sessions: live,
                    saved,
                },
            );
        }
        ClientMsg::CreateSession {
            request_id,
            shell,
            cwd,
            inherit_cwd_from,
            env,
            rows,
            cols,
            label,
        } => {
            let inherited = inherit_cwd_from
                .and_then(|id| {
                    state
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&id)
                        .map(|session| session.meta())
                })
                .and_then(|meta| process_cwd(meta.pid));
            let saved_cwd = inherit_cwd_from.and_then(|id| {
                state
                    .saved
                    .lock()
                    .unwrap()
                    .get(&id)
                    .map(|meta| meta.cwd.clone())
            });
            let cwd = inherited.or(cwd).or(saved_cwd).or_else(|| Some(home_dir()));

            let shell = if shell.trim().is_empty() {
                std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())
            } else {
                shell
            };
            let id = Uuid::new_v4();

            let spec = SpawnSpec {
                id,
                shell,
                cwd,
                rows,
                cols,
                env,
                label,
            };
            match Session::spawn(spec, &state.paths) {
                Ok(session) => {
                    let meta = session.meta();
                    state.sessions.lock().unwrap().insert(id, session);
                    state.saved.lock().unwrap().remove(&id);
                    state.orphans.lock().unwrap().remove(&id);
                    send_msg(tx, &ServerMsg::Created { request_id, meta });
                }
                Err(error) => {
                    send_error(
                        tx,
                        Some(request_id),
                        ErrorCode::SpawnFailed,
                        format!("{error:#}"),
                    );
                }
            }
        }
        ClientMsg::AgentEvent { event } => {
            let Some(session) = state.sessions.lock().unwrap().get(&event.session).cloned() else {
                send_error(tx, None, ErrorCode::NotFound, "sesión inexistente".into());
                return true;
            };
            if let Err(error) = session.handle_agent_event(event) {
                send_error(tx, None, ErrorCode::BadAgentEvent, error);
            }
        }
        ClientMsg::SetSessionLabel { session, label } => {
            if let Some(session) = state.sessions.lock().unwrap().get(&session).cloned() {
                session.set_label(&label);
            }
        }
        ClientMsg::DismissAttention {
            session,
            attention_id,
        } => {
            if let Some(session) = state.sessions.lock().unwrap().get(&session).cloned() {
                session.dismiss_attention(attention_id);
            }
        }
        ClientMsg::Attach { session } => {
            let Some(session) = state.sessions.lock().unwrap().get(&session).cloned() else {
                send_error(tx, None, ErrorCode::NotFound, "sesión inexistente".into());
                return true;
            };
            if let Err(error) = session.attach(conn_id, tx.clone()) {
                send_error(tx, None, ErrorCode::Internal, format!("{error:#}"));
            } else {
                state.orphans.lock().unwrap().remove(&session.id);
            }
        }
        ClientMsg::Detach { session } => {
            if let Some(session) = state.sessions.lock().unwrap().get(&session) {
                session.detach(conn_id);
            }
        }
        ClientMsg::Resize {
            session,
            rows,
            cols,
        } => {
            if let Some(session) = state.sessions.lock().unwrap().get(&session).cloned()
                && let Err(error) = session.resize(rows, cols)
            {
                send_error(tx, None, ErrorCode::Internal, format!("{error:#}"));
            }
        }
        ClientMsg::Kill { session } => {
            if let Some(session) = state.sessions.lock().unwrap().remove(&session) {
                session.kill();
            }
            state.saved.lock().unwrap().remove(&session);
            state.orphans.lock().unwrap().remove(&session);
        }
        ClientMsg::SetKnownSessions { ids } => {
            let known: HashSet<Uuid> = ids.into_iter().collect();
            let now = Instant::now();
            let sessions: Vec<Uuid> = state.sessions.lock().unwrap().keys().copied().collect();
            let mut orphans = state.orphans.lock().unwrap();
            for id in sessions {
                if known.contains(&id) {
                    orphans.remove(&id);
                } else {
                    orphans.entry(id).or_insert(now);
                }
            }
            drop(orphans);

            let obsolete: Vec<Uuid> = state
                .saved
                .lock()
                .unwrap()
                .keys()
                .filter(|id| !known.contains(*id))
                .copied()
                .collect();
            for id in obsolete {
                state.saved.lock().unwrap().remove(&id);
                let _ = std::fs::remove_dir_all(state.paths.sessions_dir().join(id.to_string()));
            }
        }
        ClientMsg::Snapshot { session } => {
            if let Some(session) = state.sessions.lock().unwrap().get(&session) {
                session.snapshot();
            }
        }
        ClientMsg::Ping { nonce } => {
            send_msg(tx, &ServerMsg::Pong { nonce });
        }
        ClientMsg::Shutdown => {
            state.stop.store(true, Ordering::SeqCst);
        }
    }
    true
}

fn writer_loop(mut stream: UnixStream, rx: mpsc::Receiver<Frame>) {
    while let Ok(frame) = rx.recv() {
        if write_frame(&mut stream, frame.kind, &frame.payload).is_err() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            break;
        }
    }
    let _ = stream.flush();
}

fn send_msg(tx: &Sender<Frame>, message: &ServerMsg) {
    if let Ok(payload) = serde_json::to_vec(message) {
        let _ = tx.send(Frame {
            kind: FrameKind::Control,
            payload,
        });
    }
}

fn send_error(tx: &Sender<Frame>, request_id: Option<u64>, code: ErrorCode, message: String) {
    send_msg(
        tx,
        &ServerMsg::Error {
            request_id,
            code,
            message,
        },
    );
}

fn load_saved(paths: &Paths) -> HashMap<Uuid, SessionMeta> {
    let mut saved = HashMap::new();
    let Ok(entries) = std::fs::read_dir(paths.sessions_dir()) else {
        return saved;
    };
    for entry in entries.flatten() {
        let meta_path = entry.path().join("meta.json");
        let Ok(bytes) = std::fs::read(&meta_path) else {
            continue;
        };
        if let Ok(meta) = serde_json::from_slice::<SessionMeta>(&bytes) {
            saved.insert(meta.id, meta);
        }
    }
    saved
}

fn peer_uid(stream: &UnixStream) -> Option<u32> {
    unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let result = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        );
        (result == 0).then_some(cred.uid)
    }
}

fn install_signal_handlers() {
    unsafe extern "C" fn handler(_: libc::c_int) {
        SIGNAL_STOP.store(true, Ordering::SeqCst);
    }
    unsafe {
        libc::signal(libc::SIGTERM, handler as *const () as usize);
        libc::signal(libc::SIGINT, handler as *const () as usize);
    }
}
