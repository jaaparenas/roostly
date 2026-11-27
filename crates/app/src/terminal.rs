//! Vista de una sesión del daemon: parser espejo, entrada/salida y scrollback.

use anyhow::{Context, Result};
use eframe::egui;
use roostly_core::Paths;
use roostly_core::config::SCROLLBACK_LINES;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::TryRecvError;
use termd::{
    ActivityState, AgentEvent, AgentEventKind, AttachClient, AttachResult, AttentionEvent,
    AttentionKind, AttentionState, Confidence, CreateOptions, PaneEvent, SessionMeta,
    SessionStatus, Wake, attach_with_wake, create_session, ensure_daemon, kill_session,
    list_sessions,
};
use uuid::Uuid;
use vt100::{MouseProtocolMode, Parser};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (u16, u16),
    pub cursor: (u16, u16),
}

impl Selection {
    /// Devuelve el inicio y el final en orden de lectura.
    pub fn normalized(self) -> ((u16, u16), (u16, u16)) {
        if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }

    /// Indica si la celda forma parte de la selección.
    pub fn contains(self, row: u16, col: u16) -> bool {
        let ((start_row, start_col), (end_row, end_col)) = self.normalized();
        if row < start_row || row > end_row {
            return false;
        }
        if row == start_row && col < start_col {
            return false;
        }
        if row == end_row && col > end_col {
            return false;
        }
        true
    }
}

pub struct Terminal {
    parser: Parser,
    client: AttachClient,
    pub session: Uuid,
    pub meta: SessionMeta,
    ctx: egui::Context,
    paths: Paths,
    rows: u16,
    cols: u16,
    requested_rows: u16,
    requested_cols: u16,
    pub font_size: f32,
    pub scroll_offset: usize,
    scroll_accum: f32,
    pub exited: bool,
    pub exit_code: Option<i32>,
    pub disconnected: bool,
    pub attention: Option<AttentionState>,
    pub activity: Option<ActivityState>,
    last_output: std::time::Instant,
    heuristic: Option<(String, std::time::Instant)>,
    selection: Option<Selection>,
}

impl Terminal {
    pub fn attach(
        ctx: egui::Context,
        paths: Paths,
        session: Uuid,
        meta: SessionMeta,
        font_size: f32,
    ) -> Result<Self> {
        let wake_ctx = ctx.clone();
        let wake: Wake = Arc::new(move || wake_ctx.request_repaint());
        let client = attach_with_wake(&paths, session, Some(wake))
            .with_context(|| format!("attach {session}"))?;
        let parser = parser_from_attach(&client.attach);
        let rows = client.attach.rows.max(1);
        let cols = client.attach.cols.max(1);

        let mut meta = meta;
        meta.rows = rows;
        meta.cols = cols;
        if meta.label.is_empty() {
            meta.label = client.attach.label.clone();
        }
        let attention = client.attach.attention.clone();

        Ok(Self {
            parser,
            client,
            session,
            meta,
            ctx,
            paths,
            rows,
            cols,
            requested_rows: rows,
            requested_cols: cols,
            font_size,
            scroll_offset: 0,
            scroll_accum: 0.0,
            exited: false,
            exit_code: None,
            disconnected: false,
            attention,
            activity: None,
            last_output: std::time::Instant::now(),
            heuristic: None,
            selection: None,
        })
    }

    pub fn create(
        ctx: egui::Context,
        paths: Paths,
        shell: String,
        cwd: Option<PathBuf>,
        inherit_from: Option<Uuid>,
        font_size: f32,
        label: String,
    ) -> Result<Self> {
        let meta = create_session(
            &paths,
            CreateOptions {
                shell,
                cwd,
                inherit_cwd_from: inherit_from,
                rows: 24,
                cols: 80,
                label,
            },
        )?;
        match Self::attach(ctx, paths.clone(), meta.id, meta.clone(), font_size) {
            Ok(terminal) => Ok(terminal),
            Err(error) => {
                let _ = kill_session(&paths, meta.id);
                Err(error)
            }
        }
    }

    /// Procesa los eventos pendientes del daemon. Devuelve los eventos de usage
    /// para que la app actualice las estadísticas.
    pub fn feed(&mut self) -> Vec<AgentEvent> {
        let mut usage = Vec::new();
        loop {
            match self.client.events.try_recv() {
                Ok(PaneEvent::Output(bytes)) => {
                    self.last_output = std::time::Instant::now();
                    if self
                        .attention
                        .as_ref()
                        .is_some_and(|state| state.event.confidence == Confidence::Low)
                    {
                        self.attention = None;
                    }
                    let before = self.parser.screen().scrollback_len();
                    self.parser.process(&bytes);
                    let after = self.parser.screen().scrollback_len();
                    if self.scroll_offset > 0 {
                        self.scroll_offset =
                            (self.scroll_offset + after.saturating_sub(before)).min(after);
                    }
                }
                Ok(PaneEvent::Resized { rows, cols }) => {
                    let rows = rows.max(1);
                    let cols = cols.max(1);
                    self.parser.set_size(nonzero(rows), nonzero(cols));
                    self.rows = rows;
                    self.cols = cols;
                    self.selection = None;
                    self.meta.rows = rows;
                    self.meta.cols = cols;
                    self.requested_rows = rows;
                    self.requested_cols = cols;
                    let max = self.parser.screen().scrollback_len();
                    self.scroll_offset = self.scroll_offset.min(max);
                }
                Ok(PaneEvent::Exited { code }) => {
                    self.exited = true;
                    self.exit_code = code;
                    self.meta.state = SessionStatus::Exited { code };
                }
                Ok(PaneEvent::Agent(event)) => match &event.kind {
                    AgentEventKind::Usage(_) => usage.push(event),
                    AgentEventKind::Activity { state } => self.activity = Some(*state),
                    AgentEventKind::Attention(attention) => {
                        self.attention = Some(AttentionState {
                            event: attention.clone(),
                            session: self.session,
                            since: event.timestamp,
                        });
                    }
                    AgentEventKind::AttentionClear { attention_id } => {
                        if self.attention.as_ref().is_some_and(|state| {
                            attention_id.is_none()
                                || attention_id.is_some_and(|id| id == state.event.attention_id)
                        }) {
                            self.attention = None;
                        }
                    }
                },
                Ok(PaneEvent::Attention(state)) => {
                    let keep_pending = state.is_none()
                        && self.attention.as_ref().is_some_and(|attention| {
                            matches!(
                                attention.event.kind,
                                AttentionKind::NeedsConfirmation | AttentionKind::NeedsInput
                            )
                        });
                    if !keep_pending {
                        self.attention = state;
                    }
                }
                Ok(PaneEvent::Closed) => {
                    if !self.exited {
                        self.disconnected = true;
                    }
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.exited {
                        self.disconnected = true;
                    }
                    break;
                }
            }
        }

        if self.scroll_offset > 0 {
            let offset = self
                .scroll_offset
                .min(self.parser.screen().scrollback_len());
            self.scroll_offset = offset;
            self.parser.screen_mut().set_scrollback(offset);
        }
        usage
    }

    /// Fallback cuando el agente no ofrece hooks: detecta patrones de confirmación
    /// que permanecen en pantalla. No exige silencio de output: las TUIs repintan
    /// continuamente y aun así pueden estar esperando confirmación.
    pub fn detect_heuristic_attention(&mut self, enabled: bool) {
        if !enabled || self.attention.is_some() || self.disconnected || self.exited {
            self.heuristic = None;
            return;
        }
        let Some(line) = attention_pattern(&self.parser.screen().contents()) else {
            self.heuristic = None;
            return;
        };
        let now = std::time::Instant::now();
        let same = self
            .heuristic
            .as_ref()
            .is_some_and(|(previous, _)| previous == &line);
        if !same {
            self.heuristic = Some((line, now));
            return;
        }
        let stable = self.heuristic.as_ref().is_some_and(|(_, since)| {
            now.duration_since(*since) >= std::time::Duration::from_millis(300)
        });
        if !stable {
            return;
        }
        self.attention = Some(AttentionState {
            event: AttentionEvent {
                attention_id: Uuid::new_v4(),
                kind: AttentionKind::NeedsConfirmation,
                message: line.chars().take(120).collect(),
                confidence: Confidence::Low,
            },
            session: self.session,
            since: now_ts(),
        });
        self.heuristic = None;
    }

    pub fn dismiss_attention(&mut self) {
        if let Some(state) = self.attention.take() {
            let _ = self.client.dismiss_attention(state.event.attention_id);
        }
    }

    pub fn set_label(&mut self, label: &str) {
        self.meta.label = label.to_owned();
        let _ = self.client.set_label(label);
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        if rows == self.requested_rows && cols == self.requested_cols {
            return;
        }
        self.requested_rows = rows;
        self.requested_cols = cols;
        self.selection = None;
        if let Err(error) = self.client.resize(rows, cols) {
            eprintln!("roostly: resize remoto falló: {error:#}");
            self.disconnected = true;
        }
    }

    pub fn write(&mut self, bytes: Vec<u8>) {
        if let Err(error) = self.client.input(&bytes) {
            eprintln!("roostly: input remoto falló: {error:#}");
            self.disconnected = true;
        }
    }

    pub fn screen_mut(&mut self) -> &mut vt100::Screen {
        let max = self.parser.screen().scrollback_len();
        self.scroll_offset = self.scroll_offset.min(max);
        let offset = self.scroll_offset;
        self.parser.screen_mut().set_scrollback(offset);
        self.parser.screen_mut()
    }

    pub fn selection(&self) -> Option<Selection> {
        self.selection
    }

    pub fn begin_selection(&mut self, cell: (u16, u16)) {
        self.selection = Some(Selection {
            anchor: cell,
            cursor: cell,
        });
    }

    pub fn update_selection(&mut self, cell: (u16, u16)) {
        if let Some(selection) = self.selection.as_mut() {
            selection.cursor = cell;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Selecciona toda la pantalla visible.
    pub fn select_all(&mut self, rows: u16, cols: u16) {
        if rows == 0 || cols == 0 {
            return;
        }
        self.selection = Some(Selection {
            anchor: (0, 0),
            cursor: (rows - 1, cols - 1),
        });
    }

    /// Selecciona la palabra bajo la celda (doble clic).
    pub fn select_word(&mut self, (row, col): (u16, u16)) {
        let cols = self.parser.screen().size().1.get();
        let char_at = |col: u16| {
            self.parser
                .screen()
                .cell(row, col)
                .and_then(|cell| cell.contents().chars().next())
        };
        let is_word = |ch: char| ch.is_alphanumeric() || "/._-~@:+".contains(ch);
        if !char_at(col).is_some_and(is_word) {
            self.begin_selection((row, col));
            return;
        }
        let mut start = col;
        while start > 0 && char_at(start - 1).is_some_and(is_word) {
            start -= 1;
        }
        let mut end = col;
        while end + 1 < cols && char_at(end + 1).is_some_and(is_word) {
            end += 1;
        }
        self.selection = Some(Selection {
            anchor: (row, start),
            cursor: (row, end),
        });
    }

    /// Selecciona la línea completa (triple clic).
    pub fn select_line(&mut self, (row, _): (u16, u16)) {
        let cols = self.parser.screen().size().1.get();
        self.selection = Some(Selection {
            anchor: (row, 0),
            cursor: (row, cols.saturating_sub(1)),
        });
    }

    /// Texto de la selección actual, con los finales de línea recortados.
    pub fn selected_text(&mut self) -> Option<String> {
        let selection = self.selection?;
        let ((start_row, start_col), (end_row, end_col)) = selection.normalized();
        let cols = self.parser.screen().size().1.get();
        let end_col = end_col.saturating_add(1).min(cols);
        if start_row == end_row && end_col <= start_col {
            return None;
        }
        self.parser.screen_mut().set_scrollback(self.scroll_offset);
        let text = self
            .parser
            .screen()
            .contents_between(start_row, start_col, end_row, end_col);
        let text = text
            .split('\n')
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n");
        let text = text.trim_end_matches(['\n', ' ', '\t']).to_string();
        (!text.is_empty()).then_some(text)
    }

    pub fn modes(&self) -> crate::input::Modes {
        let screen = self.parser.screen();
        crate::input::Modes {
            application_cursor: screen.application_cursor(),
            application_keypad: screen.application_keypad(),
            bracketed_paste: screen.bracketed_paste(),
        }
    }

    pub fn visible_text(&mut self) -> String {
        let offset = self.scroll_offset;
        let screen = self.parser.screen_mut();
        screen.set_scrollback(offset);
        screen.contents()
    }

    pub fn scroll_by(&mut self, lines: i32) {
        let max = self.parser.screen().scrollback_len() as i32;
        let next = (self.scroll_offset as i32 + lines).clamp(0, max) as usize;
        self.scroll_offset = next;
        self.parser.screen_mut().set_scrollback(next);
        self.selection = None;
    }

    pub fn scroll_points(&mut self, delta: f32, row_height: f32) {
        if row_height <= 0.0 {
            return;
        }
        self.scroll_accum += delta;
        let lines = (self.scroll_accum / row_height).trunc() as i32;
        if lines != 0 {
            self.scroll_accum -= lines as f32 * row_height;
            self.scroll_by(lines);
        }
    }

    /// Rueda del ratón: scrollback local o eventos para la app (TUI/alternate screen).
    pub fn scroll_wheel(
        &mut self,
        delta: f32,
        row_height: f32,
        cell: (u16, u16),
        modifiers: egui::Modifiers,
    ) {
        if row_height <= 0.0 || delta == 0.0 {
            return;
        }
        let mode = self.parser.screen().mouse_protocol_mode();
        let encoding = self.parser.screen().mouse_protocol_encoding();
        let alternate = self.parser.screen().alternate_screen();
        if mode == MouseProtocolMode::None && !alternate {
            self.scroll_points(delta, row_height);
            return;
        }

        self.scroll_accum += delta;
        let lines = (self.scroll_accum / row_height).trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_accum -= lines as f32 * row_height;
        let up = lines > 0;
        for _ in 0..lines.abs() {
            if mode != MouseProtocolMode::None {
                self.write(crate::input::encode_mouse_wheel(
                    up, cell, modifiers, encoding,
                ));
            } else {
                self.write(if up {
                    b"\x1b[A".to_vec()
                } else {
                    b"\x1b[B".to_vec()
                });
            }
        }
    }

    /// Avance de página: scrollback local o PageUp/PageDown a la app.
    pub fn scroll_page(&mut self, up: bool) {
        let alternate = self.parser.screen().alternate_screen();
        if alternate {
            self.write(if up {
                b"\x1b[5~".to_vec()
            } else {
                b"\x1b[6~".to_vec()
            });
        } else {
            let page = self.rows().saturating_sub(1).max(1) as i32;
            self.scroll_by(if up { page } else { -page });
        }
    }

    /// Guarda una imagen pegada como PNG y devuelve su ruta absoluta.
    pub fn save_paste_image(&self, image: &egui::ColorImage) -> Result<PathBuf> {
        let dir = self.paths.state_dir.join("paste");
        std::fs::create_dir_all(&dir).with_context(|| format!("crear {}", dir.display()))?;
        let mut rgba = Vec::with_capacity(image.pixels.len() * 4);
        for pixel in &image.pixels {
            rgba.extend_from_slice(&pixel.to_srgba_unmultiplied());
        }
        let path = dir.join(format!("pasted-{}-{}.png", now_ts(), Uuid::new_v4()));
        image::save_buffer_with_format(
            &path,
            &rgba,
            image.size[0] as u32,
            image.size[1] as u32,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        )
        .with_context(|| format!("guardar {}", path.display()))?;
        prune_pastes(&dir, 100);
        Ok(path)
    }

    pub fn scroll_to_top(&mut self) {
        let max = self.parser.screen().scrollback_len() as i32;
        self.scroll_by(max);
    }

    pub fn scroll_to_bottom(&mut self) {
        let offset = self.scroll_offset as i32;
        self.scroll_by(-offset);
    }

    pub fn set_font_size(&mut self, size: f32) {
        self.font_size = size.clamp(8.0, 48.0);
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    pub fn shell(&self) -> &str {
        &self.meta.shell
    }

    pub fn current_cwd(&self) -> Option<PathBuf> {
        if let Ok((live, saved)) = list_sessions(&self.paths)
            && let Some(meta) = live
                .iter()
                .chain(saved.iter())
                .find(|meta| meta.id == self.session)
        {
            return Some(meta.cwd.clone());
        }
        Some(self.meta.cwd.clone())
    }

    pub fn restore_info(&self) -> roostly_core::RestoreInfo {
        roostly_core::RestoreInfo {
            shell: self.meta.shell.clone(),
            cwd: self.meta.cwd.clone(),
        }
    }

    pub fn restart(&mut self) -> Result<()> {
        let _ = ensure_daemon(&self.paths);
        let cwd = self.current_cwd();
        let rows = self.rows.max(1);
        let cols = self.cols.max(1);

        let shell = self.meta.shell.clone();
        let old_session = self.session;

        let meta = create_session(
            &self.paths,
            CreateOptions {
                shell,
                cwd,
                inherit_cwd_from: Some(old_session),
                rows,
                cols,
                label: self.meta.label.clone(),
            },
        )?;
        let wake_ctx = self.ctx.clone();
        let wake: Wake = Arc::new(move || wake_ctx.request_repaint());
        let client = attach_with_wake(&self.paths, meta.id, Some(wake))?;
        let parser = parser_from_attach(&client.attach);
        let _ = kill_session(&self.paths, old_session);

        self.parser = parser;
        self.client = client;
        self.session = meta.id;
        self.meta = meta;
        self.rows = self.client.attach.rows.max(1);
        self.cols = self.client.attach.cols.max(1);
        self.requested_rows = self.rows;
        self.requested_cols = self.cols;
        self.scroll_offset = 0;
        self.scroll_accum = 0.0;
        self.selection = None;
        self.exited = false;
        self.exit_code = None;
        self.disconnected = false;
        self.attention = None;
        self.activity = None;
        self.last_output = std::time::Instant::now();
        self.heuristic = None;
        self.ctx.request_repaint();
        Ok(())
    }

    pub fn finished(&self) -> bool {
        self.disconnected || self.exited || matches!(self.meta.state, SessionStatus::Exited { .. })
    }

    pub fn overlay_text(&self) -> Option<String> {
        if self.disconnected {
            Some(crate::i18n::t("terminal.disconnected"))
        } else if self.exited || matches!(self.meta.state, SessionStatus::Exited { .. }) {
            let code = self.exit_code.or(match self.meta.state {
                SessionStatus::Exited { code } => code,
                _ => None,
            });
            Some(match code {
                Some(code) => {
                    crate::i18n::t_args("terminal.exited_code", &[("code", &code.to_string())])
                }
                None => crate::i18n::t("terminal.exited"),
            })
        } else {
            None
        }
    }
}

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn parser_from_attach(attach: &AttachResult) -> Parser {
    let mut parser = Parser::new(
        nonzero(attach.base_rows),
        nonzero(attach.base_cols),
        SCROLLBACK_LINES,
    );
    parser.process(attach.base.as_bytes());
    for event in &attach.events {
        match &event.kind {
            termd::JournalEventKind::Output(bytes) => parser.process(bytes),
            termd::JournalEventKind::Resize { rows, cols } => {
                parser.set_size(nonzero(*rows), nonzero(*cols));
            }
        }
    }
    parser
}

fn nonzero(value: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(value.max(1)).unwrap()
}

fn attention_pattern(contents: &str) -> Option<String> {
    const STRONG: &[&str] = &[
        "do you want to proceed?",
        "do you want to allow",
        "allow this",
        "allow once",
        "allow always",
        "needs your approval",
        "requires approval",
        "approve",
        "proceed?",
        "continue?",
        "[y/n]",
        "(y/n)",
        "yes/no",
    ];
    const WEAK: &[&str] = &[
        "esc to cancel",
        "press enter to continue",
        "waiting for your input",
        "waiting for input",
    ];
    let mut weak = None;
    for line in contents.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if STRONG.iter().any(|pattern| lower.contains(pattern)) {
            return Some(trimmed.chars().take(160).collect());
        }
        if weak.is_none() && WEAK.iter().any(|pattern| lower.contains(pattern)) {
            weak = Some(trimmed.chars().take(160).collect());
        }
    }
    weak
}

fn prune_pastes(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("png") {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|(modified, _)| *modified);
    for (_, path) in files.iter().take(files.len() - keep) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::{Selection, attention_pattern};

    #[test]
    fn selection_normalizes_and_contains() {
        let selection = Selection {
            anchor: (3, 7),
            cursor: (1, 2),
        };
        assert_eq!(selection.normalized(), ((1, 2), (3, 7)));
        assert!(!selection.contains(0, 5));
        assert!(!selection.contains(1, 1));
        assert!(selection.contains(1, 2));
        assert!(selection.contains(2, 0));
        assert!(selection.contains(3, 7));
        assert!(!selection.contains(3, 8));
        assert!(!selection.contains(4, 0));
    }

    #[test]
    fn heuristic_detects_confirmation_lines() {
        let contents = "Working...\nDo you want to proceed?\n❯ 1. Yes\n";
        assert_eq!(
            attention_pattern(contents).as_deref(),
            Some("Do you want to proceed?")
        );
        assert_eq!(
            attention_pattern("Allow once\nEsc to cancel\n").as_deref(),
            Some("Allow once")
        );
        assert_eq!(
            attention_pattern("Working...\nEsc to cancel\n").as_deref(),
            Some("Esc to cancel")
        );
    }

    #[test]
    fn heuristic_ignores_normal_output() {
        assert!(attention_pattern("cargo test\nall tests passed\n").is_none());
    }
}
