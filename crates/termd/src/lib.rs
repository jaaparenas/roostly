//! Daemon de sesiones persistentes de roostly.

pub mod client;
pub mod server;
pub mod session;

pub use client::{
    AttachClient, CreateOptions, PaneEvent, Wake, attach, attach_with_wake, create_session,
    ensure_daemon, kill_session, list_sessions, send_agent_event, set_known_sessions,
    set_session_label, shutdown,
};
pub use roostly_protocol::{
    ActivityState, AgentEvent, AgentEventKind, AttachResult, AttentionEvent, AttentionKind,
    AttentionState, Confidence, JournalEventKind, SessionMeta, SessionStatus, UsageRecord,
};
pub use server::{run_daemon, run_daemon_at};
