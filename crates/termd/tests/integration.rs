//! Integración real daemon ↔ cliente: create, attach, journal, resize y detach.

use std::num::NonZeroU16;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use roostly_core::Paths;
use roostly_protocol::{
    ActivityState, AgentEvent, AgentEventKind, AttachResult, AttentionEvent, AttentionKind,
    Confidence, EventSource, JournalEventKind, SessionStatus, SourceOrigin, UsageEvent,
};
use termd::{
    AttachClient, CreateOptions, PaneEvent, attach, create_session, kill_session, list_sessions,
    run_daemon_at, send_agent_event, set_known_sessions, shutdown,
};
use uuid::Uuid;
use vt100::Parser;

fn start_daemon() -> (tempfile::TempDir, Paths, thread::JoinHandle<()>) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::new(temp.path().join("state"), temp.path().join("run"));
    paths.ensure().unwrap();
    let daemon_paths = paths.clone();
    let handle = thread::spawn(move || {
        run_daemon_at(daemon_paths, true).unwrap();
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if std::os::unix::net::UnixStream::connect(paths.socket_path()).is_ok() {
            return (temp, paths, handle);
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("el daemon no abrió el socket");
}

fn nz(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value.max(1)).unwrap()
}

fn replay(attach: &AttachResult) -> Parser {
    let mut parser = Parser::new(nz(attach.base_rows), nz(attach.base_cols), 5_000);
    parser.process(attach.base.as_bytes());
    for event in &attach.events {
        match &event.kind {
            JournalEventKind::Output(bytes) => parser.process(bytes),
            JournalEventKind::Resize { rows, cols } => parser.set_size(nz(*rows), nz(*cols)),
        }
    }
    parser
}

fn wait_for(client: &AttachClient, parser: &mut Parser, needle: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match client.events.recv_timeout(Duration::from_millis(50)) {
            Ok(PaneEvent::Output(bytes)) => parser.process(&bytes),
            Ok(PaneEvent::Resized { rows, cols }) => parser.set_size(nz(rows), nz(cols)),
            Ok(PaneEvent::Exited { .. }) | Ok(PaneEvent::Closed) => break,
            Ok(PaneEvent::Agent(_)) | Ok(PaneEvent::Attention(_)) => {}
            Err(_) => {}
        }
        if parser.screen().contents().contains(needle) {
            return true;
        }
    }
    parser.screen().contents().contains(needle)
}

#[test]
fn new_session_inherits_cwd_from_live_session() {
    let (_temp, paths, daemon) = start_daemon();

    let first = create_session(
        &paths,
        CreateOptions {
            shell: "/bin/sh".into(),
            cwd: Some(PathBuf::from("/tmp")),
            inherit_cwd_from: None,
            rows: 24,
            cols: 80,
            label: "test".into(),
        },
    )
    .unwrap();
    let client = attach(&paths, first.id).unwrap();
    client.input(b"cd /var\n").expect("cd");
    thread::sleep(Duration::from_millis(300));

    let second = create_session(
        &paths,
        CreateOptions {
            shell: "/bin/sh".into(),
            cwd: None,
            inherit_cwd_from: Some(first.id),
            rows: 24,
            cols: 80,
            label: "test".into(),
        },
    )
    .unwrap();
    assert_eq!(second.cwd, PathBuf::from("/var"));

    drop(client);
    kill_session(&paths, second.id).unwrap();
    kill_session(&paths, first.id).unwrap();
    thread::sleep(Duration::from_millis(150));
    shutdown(&paths).unwrap();
    daemon.join().expect("join daemon");
}

#[test]
fn daemon_create_echo_resize_reattach_and_kill() {
    let (_temp, paths, daemon) = start_daemon();

    let meta = create_session(
        &paths,
        CreateOptions {
            shell: "/bin/sh".into(),
            cwd: Some(PathBuf::from("/tmp")),
            inherit_cwd_from: None,
            rows: 24,
            cols: 80,
            label: "test".into(),
        },
    )
    .unwrap();
    assert_eq!(meta.rows, 24);
    assert_eq!(meta.cols, 80);
    assert!(matches!(meta.state, SessionStatus::Running));

    let client = attach(&paths, meta.id).unwrap();
    let mut parser = replay(&client.attach);
    client.input(b"printf 'hola-daemon\\n'\n").expect("input");
    assert!(
        wait_for(&client, &mut parser, "hola-daemon", Duration::from_secs(3)),
        "no llegó la salida"
    );
    assert!(
        parser.screen().contents().contains("printf 'hola-daemon"),
        "la línea de comando desapareció de la pantalla del daemon: {:?}",
        parser.screen().contents()
    );

    // Detach y reattach: el journal debe reconstruir lo anterior.
    drop(client);
    thread::sleep(Duration::from_millis(120));
    let client = attach(&paths, meta.id).expect("reattach");
    let mut parser = replay(&client.attach);
    assert!(
        parser.screen().contents().contains("hola-daemon"),
        "el journal no reconstruyó el historial"
    );
    assert!(
        parser.screen().contents().contains("printf 'hola-daemon"),
        "el journal perdió la línea de comando: {:?}",
        parser.screen().contents()
    );

    // Resize real: debe llegar el ack y el PTY debe reflejarlo.
    client.resize(30, 100).expect("resize");
    let mut resized = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !resized {
        match client.events.recv_timeout(Duration::from_millis(50)) {
            Ok(PaneEvent::Resized { rows, cols }) => {
                resized = true;
                assert_eq!((rows, cols), (30, 100));
                parser.set_size(nz(rows), nz(cols));
            }
            Ok(PaneEvent::Output(bytes)) => parser.process(&bytes),
            _ => {}
        }
    }
    assert!(resized, "no llegó Resized");

    client.input(b"stty size\n").expect("input");
    assert!(
        wait_for(&client, &mut parser, "30 100", Duration::from_secs(3)),
        "el PTY no refleja el resize"
    );

    let (live, _saved) = list_sessions(&paths).unwrap();
    let live_meta = live.iter().find(|m| m.id == meta.id).unwrap();
    assert_eq!(live_meta.rows, 30);
    assert_eq!(live_meta.cols, 100);

    // La sesión sigue viva con el cliente desconectado.
    drop(client);
    thread::sleep(Duration::from_millis(120));
    let client = attach(&paths, meta.id).expect("tercer attach");
    client.input(b"printf 'sigue-viva\\n'\n").expect("input");
    let mut parser = replay(&client.attach);
    assert!(
        wait_for(&client, &mut parser, "sigue-viva", Duration::from_secs(3)),
        "la sesión no sobrevivió al detach"
    );
    drop(client);

    kill_session(&paths, meta.id).unwrap();
    thread::sleep(Duration::from_millis(150));
    let (live, saved) = list_sessions(&paths).unwrap();
    assert!(live.iter().all(|m| m.id != meta.id));
    assert!(saved.iter().all(|m| m.id != meta.id));

    set_known_sessions(&paths, &[]).unwrap();
    shutdown(&paths).unwrap();
    daemon.join().expect("join daemon");
}

#[test]
fn attention_and_usage_roundtrip() {
    let (_temp, paths, daemon) = start_daemon();
    let meta = create_session(
        &paths,
        CreateOptions {
            shell: "/bin/sh".into(),
            cwd: Some(PathBuf::from("/tmp")),
            inherit_cwd_from: None,
            rows: 24,
            cols: 80,
            label: "api".into(),
        },
    )
    .unwrap();
    assert_eq!(meta.label, "api");
    let client = attach(&paths, meta.id).unwrap();
    assert_eq!(client.attach.label, "api");

    let attention = AgentEvent {
        session: meta.id,
        event_id: Uuid::new_v4(),
        timestamp: 1_800_000_000,
        source: EventSource {
            origin: SourceOrigin::Hook,
            name: "test".into(),
        },
        kind: AgentEventKind::Attention(AttentionEvent {
            attention_id: Uuid::new_v4(),
            kind: AttentionKind::NeedsConfirmation,
            message: "Allow test?".into(),
            confidence: Confidence::High,
        }),
    };
    send_agent_event(&paths, attention.clone()).unwrap();

    let mut got_attention = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !got_attention {
        if let Ok(PaneEvent::Attention(Some(state))) =
            client.events.recv_timeout(Duration::from_millis(50))
        {
            assert_eq!(state.event.kind, AttentionKind::NeedsConfirmation);
            assert_eq!(state.event.message, "Allow test?");
            got_attention = true;
        }
    }
    assert!(got_attention, "no llegó AttentionUpdated");

    // Un evento de actividad idle no debe borrar una confirmación pendiente.
    let idle = AgentEvent {
        session: meta.id,
        event_id: Uuid::new_v4(),
        timestamp: 1_800_000_001,
        source: EventSource {
            origin: SourceOrigin::Hook,
            name: "test".into(),
        },
        kind: AgentEventKind::Activity {
            state: ActivityState::Idle,
        },
    };
    send_agent_event(&paths, idle).unwrap();
    thread::sleep(Duration::from_millis(120));

    let usage = AgentEvent {
        session: meta.id,
        event_id: Uuid::new_v4(),
        timestamp: 1_800_000_001,
        source: EventSource {
            origin: SourceOrigin::Hook,
            name: "test".into(),
        },
        kind: AgentEventKind::Usage(UsageEvent {
            input_tokens: 1234,
            output_tokens: 56,
            model: Some("test-model".into()),
            turn_id: Some("turn-1".into()),
        }),
    };
    send_agent_event(&paths, usage).unwrap();
    thread::sleep(Duration::from_millis(120));
    let data = std::fs::read_to_string(paths.usage_dir().join("events.jsonl")).unwrap();
    assert!(data.contains("\"input_tokens\":1234"));
    assert!(data.contains("\"output_tokens\":56"));

    // Reattach: el estado de atención debe venir en AttachResult.
    drop(client);
    thread::sleep(Duration::from_millis(80));
    let client = attach(&paths, meta.id).unwrap();
    assert!(client.attach.attention.is_some());
    client
        .dismiss_attention(client.attach.attention.as_ref().unwrap().event.attention_id)
        .unwrap();
    let mut cleared = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !cleared {
        if let Ok(PaneEvent::Attention(None)) =
            client.events.recv_timeout(Duration::from_millis(50))
        {
            cleared = true;
        }
    }
    assert!(cleared, "no llegó el clear de atención");

    drop(client);
    kill_session(&paths, meta.id).unwrap();
    shutdown(&paths).unwrap();
    daemon.join().unwrap();
}
