//! Validación del journal de reconstrucción del SDD (ADR-005).
//!
//! No forma parte del runtime de M0: demuestra que una base + eventos
//! `Output`/`Resize` reconstruyen el parser exactamente, incluido el
//! scrollback, siempre que la base sea el estado inicial (o un checkpoint).

use std::num::NonZeroU16;

use vt100::Parser;

#[derive(Clone, Debug)]
enum Event {
    Output(Vec<u8>),
    Resize { rows: u16, cols: u16 },
}

fn nz(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value.max(1)).unwrap()
}

fn parser(rows: u16, cols: u16) -> Parser {
    Parser::new(nz(rows), nz(cols), 5_000)
}

#[test]
fn base_plus_journal_reconstructs_screen_and_scrollback() {
    let base_rows = 10;
    let base_cols = 40;
    let mut live = parser(base_rows, base_cols);
    // Base tomada al inicio de la sesión: el journal cubre toda la vida.
    let base = live.screen().state_formatted();
    let mut events = Vec::new();

    for index in 0..30 {
        let line = format!("linea {index:02} \x1b[31mrojo\x1b[0m\r\n");
        live.process(line.as_bytes());
        events.push(Event::Output(line.into_bytes()));
    }

    live.set_size(nz(12), nz(50));
    events.push(Event::Resize { rows: 12, cols: 50 });

    let chunk = b"\x1b[2J\x1b[Hbase inicial\r\n".to_vec();
    live.process(&chunk);
    events.push(Event::Output(chunk));

    let chunk = b"extra con \x1b[32mverde\x1b[0m\r\n".repeat(20);
    live.process(&chunk);
    events.push(Event::Output(chunk));

    let chunk = b"\x1b[1;1Hhola\x1b[3;5Hmundo".to_vec();
    live.process(&chunk);
    events.push(Event::Output(chunk));

    live.set_size(nz(8), nz(60));
    events.push(Event::Resize { rows: 8, cols: 60 });

    let chunk = b"tras resize\r\n".to_vec();
    live.process(&chunk);
    events.push(Event::Output(chunk));

    let mut reconstructed = parser(base_rows, base_cols);
    reconstructed.process(base.as_bytes());
    for event in &events {
        match event {
            Event::Output(bytes) => reconstructed.process(bytes),
            Event::Resize { rows, cols } => reconstructed.set_size(nz(*rows), nz(*cols)),
        }
    }

    assert_eq!(reconstructed.screen().size(), live.screen().size());
    assert_eq!(
        reconstructed.screen().contents_formatted_basic(),
        live.screen().contents_formatted_basic()
    );
    assert_eq!(
        reconstructed.screen().scrollback_len(),
        live.screen().scrollback_len()
    );

    let offsets = [
        0,
        1,
        live.screen().scrollback_len() / 2,
        live.screen().scrollback_len(),
    ];
    for offset in offsets {
        live.screen_mut().set_scrollback(offset);
        reconstructed.screen_mut().set_scrollback(offset);
        assert_eq!(
            reconstructed.screen().contents(),
            live.screen().contents(),
            "difieren con scrollback offset {offset}"
        );
    }
}

#[test]
fn checkpoint_preserves_visible_screen_but_drops_older_scrollback() {
    let rows = 6;
    let cols = 40;
    let mut live = parser(rows, cols);

    for index in 0..50 {
        live.process(format!("historial {index:02}\r\n").as_bytes());
    }
    assert!(live.screen().scrollback_len() > 0);

    // Un checkpoint es "state_formatted()" de la pantalla visible.
    let base = live.screen().state_formatted();
    let history_before = live.screen().scrollback_len();

    live.process(b"despues del checkpoint\r\n");

    let mut reconstructed = parser(rows, cols);
    reconstructed.process(base.as_bytes());
    reconstructed.process(b"despues del checkpoint\r\n");

    assert_eq!(
        reconstructed.screen().contents_formatted_basic(),
        live.screen().contents_formatted_basic(),
        "la pantalla visible sí debe coincidir"
    );
    assert!(
        reconstructed.screen().scrollback_len() < history_before,
        "el checkpoint no debe reconstruir el historial anterior"
    );
}
