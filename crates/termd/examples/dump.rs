//! Utilidad de diagnóstico: reconstruye la pantalla de una sesión viva.

use std::num::NonZeroU16;

use roostly_core::Paths;
use termd::{JournalEventKind, attach};
use uuid::Uuid;
use vt100::Parser;

fn main() {
    let id: Uuid = std::env::args()
        .nth(1)
        .expect("uso: dump <session-id>")
        .parse()
        .expect("session-id inválido");
    let paths = Paths::from_env();
    let client = attach(&paths, id).expect("attach");
    let result = &client.attach;
    let mut parser = Parser::new(
        NonZeroU16::new(result.base_rows).unwrap(),
        NonZeroU16::new(result.base_cols).unwrap(),
        5_000,
    );
    eprintln!("base={:?}", result.base);
    parser.process(result.base.as_bytes());
    for event in &result.events {
        if let JournalEventKind::Resize { rows, cols } = &event.kind {
            eprintln!("resize seq={} -> {}x{}", event.seq, rows, cols);
        }
        match &event.kind {
            JournalEventKind::Output(bytes) => parser.process(bytes),
            JournalEventKind::Resize { rows, cols } => parser.set_size(
                NonZeroU16::new(*rows).unwrap(),
                NonZeroU16::new(*cols).unwrap(),
            ),
        }
    }
    eprintln!(
        "rows={} cols={} end_seq={} events={}",
        result.rows,
        result.cols,
        result.end_seq,
        result.events.len()
    );
    println!("{}", parser.screen().contents());
}
