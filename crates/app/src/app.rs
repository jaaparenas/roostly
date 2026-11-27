//! M1: pestañas sobre el workspace, con una terminal por pestaña.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::text::{CCursor, CCursorRange, LayoutJob, TextWrapping};
use eframe::egui::{
    self, Align, Align2, Button, Color32, CornerRadius, CursorIcon, Event, EventFilter, FontId, Id,
    Key, Label, Margin, Modifiers, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextEdit,
    TextFormat, Vec2, ViewportCommand,
};
use roostly_core::config::{
    APP_DISPLAY_NAME, DEFAULT_FONT_SIZE, DIVIDER_HIT_PX, MIN_PANE_COLS, MIN_PANE_ROWS,
    STATE_DEBOUNCE_MS,
};
use roostly_core::geometry::Rect as CoreRect;
use roostly_core::{
    LayoutNode, LocalePreference, Metrics, PaneId, Paths, RestoreInfo, SplitDirection, Store, Tab,
    TabId, Workspace, compute_layout,
};
use termd::{ensure_daemon, kill_session, list_sessions, set_known_sessions};

use crate::i18n::t;
use crate::input::{self, Modes};
use crate::terminal::Terminal;
use crate::theme;

pub struct RoostlyApp {
    workspace: Workspace,
    terminals: HashMap<PaneId, Terminal>,
    font_size: f32,
    next_tab_number: u32,
    renaming: Option<RenameState>,
    last_error: Option<String>,
    last_title: String,
    show_shortcuts: bool,
    show_about: bool,
    pane_rects: Vec<(PaneId, Rect)>,
    dragging_divider: Option<roostly_core::SplitId>,
    paths: Paths,
    store: Store,
    last_saved: Vec<u8>,
    last_save_at: Instant,
    next_recovery: Instant,
    usage_records: Vec<termd::UsageRecord>,
    session_usage: std::collections::HashMap<uuid::Uuid, (u64, u64)>,
    show_settings: bool,
    show_stats: bool,
    stats_period: crate::usage::Period,
    export_status: Option<String>,
    clipboard: Option<arboard::Clipboard>,
    dragging_tab: Option<TabId>,
}

struct RenameState {
    tab: TabId,
    buffer: String,
    focus: bool,
}

enum TabAction {
    None,
    New,
    Select(TabId),
    Close(TabId),
    StartRename(TabId),
}

#[derive(Debug, Clone, Copy)]
enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
}

impl RoostlyApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install(&cc.egui_ctx);

        let paths = Paths::from_env();
        let _ = paths.ensure();
        let store = Store::new(paths.state_dir.clone());
        let (mut workspace, load_error) = match store.load() {
            Ok(Some(workspace)) => (workspace, None),
            Ok(None) => (Workspace::new(), None),
            Err(error) => (
                Workspace::new(),
                Some(crate::i18n::with_detail(
                    "error.load_state",
                    format!("{error}"),
                )),
            ),
        };
        workspace.repair();
        crate::i18n::apply(workspace.settings.locale);

        cc.egui_ctx
            .send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(
                workspace.window.width,
                workspace.window.height,
            )));
        if workspace.window.maximized {
            cc.egui_ctx
                .send_viewport_cmd(ViewportCommand::Maximized(true));
        }

        let font_size = workspace.window.font_size;
        let _ = crate::usage::prune(&paths, workspace.settings.usage_retention_months, now_ts());
        let usage_records = crate::usage::load(&paths);
        let mut session_usage: std::collections::HashMap<uuid::Uuid, (u64, u64)> =
            std::collections::HashMap::new();
        for record in &usage_records {
            let entry = session_usage.entry(record.session).or_default();
            entry.0 = entry.0.saturating_add(record.input_tokens);
            entry.1 = entry.1.saturating_add(record.output_tokens);
        }
        let mut app = Self {
            workspace,
            terminals: HashMap::new(),
            font_size,
            next_tab_number: 1,
            renaming: None,
            last_error: load_error,
            last_title: String::new(),
            show_shortcuts: false,
            show_about: false,
            pane_rects: Vec::new(),
            dragging_divider: None,
            paths: paths.clone(),
            store,
            last_saved: Vec::new(),
            last_save_at: Instant::now(),
            next_recovery: Instant::now(),
            usage_records,
            session_usage,
            show_settings: false,
            show_stats: false,
            stats_period: crate::usage::Period::Days7,
            export_status: None,
            clipboard: None,
            dragging_tab: None,
        };
        app.next_tab_number = app.workspace.tabs.len() as u32 + 1;

        if let Err(error) = ensure_daemon(&paths) {
            app.last_error = Some(crate::i18n::with_detail(
                "error.start_daemon",
                format!("{error:#}"),
            ));
        }

        if app.workspace.tabs.is_empty() {
            app.create_tab(&cc.egui_ctx);
        } else {
            app.restore_sessions(&cc.egui_ctx);
        }
        app.sync_known_sessions();
        app.save_now(&cc.egui_ctx);
        app
    }

    fn recover_disconnected(&mut self, ctx: &egui::Context) {
        if Instant::now() < self.next_recovery
            || !self
                .terminals
                .values()
                .any(|terminal| terminal.disconnected)
        {
            return;
        }
        self.next_recovery = Instant::now() + Duration::from_secs(2);

        if let Err(error) = ensure_daemon(&self.paths) {
            self.last_error = Some(crate::i18n::with_detail(
                "error.restart_daemon",
                format!("{error:#}"),
            ));
            return;
        }
        let (live, _saved) = match list_sessions(&self.paths) {
            Ok(result) => result,
            Err(error) => {
                self.last_error = Some(crate::i18n::with_detail(
                    "error.list_sessions",
                    format!("{error:#}"),
                ));
                return;
            }
        };

        let jobs: Vec<(PaneId, uuid::Uuid, RestoreInfo)> = self
            .terminals
            .iter()
            .filter(|(_, terminal)| terminal.disconnected)
            .map(|(pane, terminal)| (*pane, terminal.session, terminal.restore_info()))
            .collect();
        if jobs.is_empty() {
            return;
        }

        let mut recovered = false;
        for (pane, old_session, restore) in jobs {
            let label = self
                .workspace
                .tabs
                .iter()
                .find(|tab| tab.pane_ids().contains(&pane))
                .map(|tab| tab.name.clone())
                .unwrap_or_default();
            let terminal =
                if let Some(meta) = live.iter().find(|meta| meta.id == old_session).cloned() {
                    Terminal::attach(
                        ctx.clone(),
                        self.paths.clone(),
                        meta.id,
                        meta,
                        self.font_size,
                    )
                } else {
                    Terminal::create(
                        ctx.clone(),
                        self.paths.clone(),
                        restore.shell,
                        Some(restore.cwd),
                        None,
                        self.font_size,
                        label,
                    )
                };

            match terminal {
                Ok(terminal) => {
                    if let Some(tab_id) = self
                        .workspace
                        .tabs
                        .iter()
                        .find(|tab| tab.pane_ids().contains(&pane))
                        .map(|tab| tab.id)
                    {
                        self.workspace.set_session(tab_id, pane, terminal.session);
                        self.workspace
                            .set_restore(tab_id, pane, terminal.restore_info());
                    }
                    self.terminals.insert(pane, terminal);
                    recovered = true;
                }
                Err(error) => {
                    self.last_error = Some(crate::i18n::with_detail(
                        "error.restore_pane",
                        format!("{error:#}"),
                    ));
                }
            }
        }

        if recovered {
            self.last_error = Some(t("error.daemon_restarted"));
            self.sync_known_sessions();
        }
    }

    fn restore_sessions(&mut self, ctx: &egui::Context) {
        let (live, saved) = match list_sessions(&self.paths) {
            Ok(result) => result,
            Err(error) => {
                self.last_error = Some(crate::i18n::with_detail(
                    "error.list_sessions",
                    format!("{error:#}"),
                ));
                (Vec::new(), Vec::new())
            }
        };

        let mut jobs = Vec::new();
        for tab in &self.workspace.tabs {
            for pane in tab.pane_ids() {
                let (session, restore) = match tab.layout.find_pane(pane) {
                    Some(LayoutNode::Pane {
                        session, restore, ..
                    }) => (*session, restore.clone()),
                    _ => (None, None),
                };
                jobs.push((tab.id, tab.name.clone(), pane, session, restore));
            }
        }

        for (tab_id, tab_name, pane, session, restore) in jobs {
            let live_meta = session.and_then(|id| live.iter().find(|meta| meta.id == id).cloned());
            let saved_meta =
                session.and_then(|id| saved.iter().find(|meta| meta.id == id).cloned());

            let terminal = if let Some(meta) = live_meta {
                Terminal::attach(
                    ctx.clone(),
                    self.paths.clone(),
                    meta.id,
                    meta.clone(),
                    self.font_size,
                )
                .or_else(|_| {
                    Terminal::create(
                        ctx.clone(),
                        self.paths.clone(),
                        meta.shell.clone(),
                        Some(meta.cwd.clone()),
                        None,
                        self.font_size,
                        tab_name.clone(),
                    )
                })
            } else if let Some(meta) = saved_meta {
                Terminal::create(
                    ctx.clone(),
                    self.paths.clone(),
                    meta.shell.clone(),
                    Some(meta.cwd.clone()),
                    None,
                    self.font_size,
                    tab_name.clone(),
                )
            } else {
                let shell = restore
                    .as_ref()
                    .map(|info| info.shell.clone())
                    .unwrap_or_else(default_shell);
                let cwd = restore
                    .as_ref()
                    .map(|info| info.cwd.clone())
                    .or_else(home_dir);
                Terminal::create(
                    ctx.clone(),
                    self.paths.clone(),
                    shell,
                    cwd,
                    None,
                    self.font_size,
                    tab_name.clone(),
                )
            };

            match terminal {
                Ok(terminal) => {
                    self.workspace.set_session(tab_id, pane, terminal.session);
                    self.workspace
                        .set_restore(tab_id, pane, terminal.restore_info());
                    self.terminals.insert(pane, terminal);
                }
                Err(error) => {
                    self.last_error =
                        Some(format!("{} {pane}: {error:#}", t("error.restore_pane")));
                }
            }
        }
    }

    fn create_tab(&mut self, ctx: &egui::Context) {
        let (inherit, shell, cwd) = match self
            .active_pane()
            .and_then(|pane| self.terminals.get(&pane))
        {
            Some(terminal) => (
                Some(terminal.session),
                terminal.shell().to_owned(),
                terminal.current_cwd(),
            ),
            None => (None, default_shell(), home_dir()),
        };
        let number = self.next_tab_number.to_string();
        let name = crate::i18n::t_args("tab.default_name", &[("number", &number)]);

        match Terminal::create(
            ctx.clone(),
            self.paths.clone(),
            shell,
            cwd,
            inherit,
            self.font_size,
            name.clone(),
        ) {
            Ok(terminal) => {
                let tab = Tab::new(name);
                let tab_id = tab.id;
                let pane = tab.pane_ids()[0];
                self.workspace.insert_tab(tab, true);
                self.workspace.set_session(tab_id, pane, terminal.session);
                self.workspace
                    .set_restore(tab_id, pane, terminal.restore_info());
                self.terminals.insert(pane, terminal);
                self.next_tab_number += 1;
                self.last_error = None;
                self.sync_known_sessions();
            }
            Err(error) => {
                self.last_error = Some(crate::i18n::with_detail(
                    "error.open_terminal",
                    format!("{error:#}"),
                ));
            }
        }
    }

    fn close_tab(&mut self, tab_id: TabId) {
        self.commit_rename();
        let panes = self
            .workspace
            .tab(tab_id)
            .map(Tab::pane_ids)
            .unwrap_or_default();
        for pane in panes {
            if let Some(terminal) = self.terminals.remove(&pane) {
                let _ = kill_session(&self.paths, terminal.session);
            }
        }
        self.workspace.close_tab(tab_id);
        self.sync_known_sessions();
    }

    fn active_pane(&self) -> Option<PaneId> {
        let tab = self.workspace.active_tab()?;
        tab.focused_pane.or_else(|| tab.pane_ids().first().copied())
    }

    fn sync_known_sessions(&self) {
        let ids: Vec<_> = self
            .terminals
            .values()
            .map(|terminal| terminal.session)
            .collect();
        let _ = set_known_sessions(&self.paths, &ids);
    }

    fn save_now(&mut self, ctx: &egui::Context) {
        if let Some(size) = ctx.input(|input| input.viewport().inner_rect.map(|rect| rect.size()))
            && size.x.is_finite()
            && size.y.is_finite()
            && size.x >= 400.0
            && size.y >= 300.0
        {
            self.workspace.window.width = size.x;
            self.workspace.window.height = size.y;
        }
        self.workspace.window.font_size = self.font_size;
        self.workspace.repair();

        if let Ok(bytes) = serde_json::to_vec_pretty(&self.workspace)
            && bytes != self.last_saved
        {
            match self.store.save(&self.workspace) {
                Ok(()) => self.last_saved = bytes,
                Err(error) => {
                    self.last_error =
                        Some(crate::i18n::with_detail("error.save", format!("{error}")))
                }
            }
        }
        self.last_save_at = Instant::now();
    }

    fn maybe_save(&mut self, ctx: &egui::Context) {
        if self.last_save_at.elapsed() >= Duration::from_millis(STATE_DEBOUNCE_MS) {
            self.save_now(ctx);
        }
    }

    fn cycle_tab(&mut self, delta: isize) {
        self.commit_rename();
        let ids: Vec<TabId> = self.workspace.tabs.iter().map(|tab| tab.id).collect();
        if ids.is_empty() {
            return;
        }
        let current = self
            .workspace
            .active_tab
            .and_then(|active| ids.iter().position(|id| *id == active))
            .unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(ids.len() as isize) as usize;
        self.workspace.set_active_tab(ids[next]);
    }

    fn start_rename(&mut self, tab_id: TabId) {
        self.commit_rename();
        if let Some(tab) = self.workspace.tab(tab_id) {
            self.renaming = Some(RenameState {
                tab: tab_id,
                buffer: tab.name.clone(),
                focus: true,
            });
        }
    }

    fn split_focused(&mut self, ctx: &egui::Context, direction: SplitDirection) {
        let Some(tab_id) = self.workspace.active_tab else {
            return;
        };
        let Some(pane) = self.workspace.tab(tab_id).and_then(|tab| tab.focused_pane) else {
            return;
        };
        let (inherit, shell, cwd) = match self.terminals.get(&pane) {
            Some(terminal) => (
                Some(terminal.session),
                terminal.shell().to_owned(),
                terminal.current_cwd(),
            ),
            None => (None, default_shell(), home_dir()),
        };
        let label = self
            .workspace
            .tab(tab_id)
            .map(|tab| tab.name.clone())
            .unwrap_or_default();

        let terminal = match Terminal::create(
            ctx.clone(),
            self.paths.clone(),
            shell,
            cwd,
            inherit,
            self.font_size,
            label,
        ) {
            Ok(terminal) => terminal,
            Err(error) => {
                self.last_error = Some(crate::i18n::with_detail(
                    "error.open_terminal",
                    format!("{error:#}"),
                ));
                return;
            }
        };

        match self
            .workspace
            .split_pane(tab_id, pane, direction, Some(terminal.session))
        {
            Ok(new_pane) => {
                self.workspace
                    .set_restore(tab_id, new_pane, terminal.restore_info());
                self.terminals.insert(new_pane, terminal);
                self.last_error = None;
                self.sync_known_sessions();
            }
            Err(error) => {
                let _ = kill_session(&self.paths, terminal.session);
                self.last_error = Some(crate::i18n::with_detail(
                    "error.split_pane",
                    format!("{error}"),
                ));
            }
        }
    }

    fn close_focused_pane(&mut self) {
        self.commit_rename();
        let Some(tab_id) = self.workspace.active_tab else {
            return;
        };
        let Some(pane) = self.workspace.tab(tab_id).and_then(|tab| tab.focused_pane) else {
            return;
        };
        match self.workspace.close_pane(tab_id, pane) {
            Ok(_) => {
                if let Some(terminal) = self.terminals.remove(&pane) {
                    let _ = kill_session(&self.paths, terminal.session);
                }
                self.sync_known_sessions();
            }
            Err(error) => {
                self.last_error = Some(crate::i18n::with_detail(
                    "error.close_pane",
                    format!("{error}"),
                ));
            }
        }
    }

    fn focus_in_direction(&mut self, direction: FocusDirection) {
        let Some(tab_id) = self.workspace.active_tab else {
            return;
        };
        let Some(current) = self.workspace.tab(tab_id).and_then(|tab| tab.focused_pane) else {
            return;
        };
        let Some((_, current_rect)) = self.pane_rects.iter().find(|(pane, _)| *pane == current)
        else {
            return;
        };
        let center = current_rect.center();
        let mut best: Option<(PaneId, f32)> = None;

        for (pane, rect) in &self.pane_rects {
            if *pane == current {
                continue;
            }
            let candidate = rect.center();
            let (in_direction, primary, secondary) = match direction {
                FocusDirection::Left => (
                    candidate.x < center.x - 1.0,
                    center.x - candidate.x,
                    (candidate.y - center.y).abs(),
                ),
                FocusDirection::Right => (
                    candidate.x > center.x + 1.0,
                    candidate.x - center.x,
                    (candidate.y - center.y).abs(),
                ),
                FocusDirection::Up => (
                    candidate.y < center.y - 1.0,
                    center.y - candidate.y,
                    (candidate.x - center.x).abs(),
                ),
                FocusDirection::Down => (
                    candidate.y > center.y + 1.0,
                    candidate.y - center.y,
                    (candidate.x - center.x).abs(),
                ),
            };
            if !in_direction {
                continue;
            }
            let score = primary + secondary * 2.0;
            if best.is_none_or(|(_, best_score)| score < best_score) {
                best = Some((*pane, score));
            }
        }

        if let Some((pane, _)) = best
            && let Some(tab) = self.workspace.tab_mut(tab_id)
        {
            tab.focused_pane = Some(pane);
        }
    }

    fn commit_rename(&mut self) {
        if let Some(state) = self.renaming.take() {
            let name = state.buffer.trim();
            if !name.is_empty() {
                self.workspace.rename_tab(state.tab, name);
            }
        }
    }

    fn set_font_size(&mut self, size: f32) {
        self.font_size = size.clamp(8.0, 48.0);
        self.workspace.window.font_size = self.font_size;
        for terminal in self.terminals.values_mut() {
            terminal.set_font_size(self.font_size);
        }
    }

    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }

    fn copy_pane(&mut self, ctx: &egui::Context, pane: PaneId) {
        if let Some(terminal) = self.terminals.get_mut(&pane) {
            let text = if terminal.selection().is_some() {
                terminal.selected_text().unwrap_or_default()
            } else {
                terminal.visible_text()
            };
            if !text.is_empty() {
                ctx.copy_text(text);
            }
        }
    }

    fn copy_screen(&mut self, ctx: &egui::Context) {
        if let Some(pane) = self.active_pane() {
            self.copy_pane(ctx, pane);
        }
    }

    fn paste_text_into(&mut self, pane: PaneId, text: &str) {
        let Some(terminal) = self.terminals.get_mut(&pane) else {
            return;
        };
        let bracketed = terminal.modes().bracketed_paste;
        terminal.write(input::encode_paste(text, bracketed));
    }

    fn paste_clipboard_into(&mut self, pane: PaneId) {
        let text = self
            .clipboard()
            .and_then(|clipboard| clipboard.get_text().ok());
        match text {
            Some(text) => self.paste_text_into(pane, &text),
            None => self.last_error = Some(crate::i18n::t("error.clipboard")),
        }
    }

    fn paste_clipboard(&mut self) {
        if let Some(pane) = self.active_pane() {
            self.paste_clipboard_into(pane);
        }
    }

    fn focus_pane(&mut self, pane: PaneId) {
        if let Some(tab_id) = self.workspace.active_tab
            && let Some(tab) = self.workspace.tab_mut(tab_id)
        {
            tab.focused_pane = Some(pane);
        }
    }

    fn run_pane_action(&mut self, ctx: &egui::Context, pane: PaneId, action: PaneAction) {
        match action {
            PaneAction::Copy => self.copy_pane(ctx, pane),
            PaneAction::Paste => self.paste_clipboard_into(pane),
            PaneAction::SelectAll(rows, cols) => {
                let text = self.terminals.get_mut(&pane).and_then(|terminal| {
                    terminal.select_all(rows, cols);
                    terminal.selected_text()
                });
                if let Some(text) = text {
                    self.set_primary(&text);
                }
            }
            PaneAction::NewTab => {
                self.commit_rename();
                self.create_tab(ctx);
            }
            PaneAction::Split(direction) => {
                self.focus_pane(pane);
                self.commit_rename();
                self.split_focused(ctx, direction);
            }
            PaneAction::ClosePane(target) => {
                self.focus_pane(target);
                self.close_focused_pane();
            }
            PaneAction::Preferences => self.show_settings = true,
            PaneAction::Statistics => self.show_stats = true,
        }
    }

    /// Copia el texto a la selección primaria de X11 (clic central).
    #[cfg(target_os = "linux")]
    fn set_primary(&mut self, text: &str) {
        use arboard::{LinuxClipboardKind, SetExtLinux};
        if let Some(clipboard) = self.clipboard() {
            let _ = clipboard
                .set()
                .clipboard(LinuxClipboardKind::Primary)
                .text(text.to_owned());
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn set_primary(&mut self, _text: &str) {}

    #[cfg(target_os = "linux")]
    fn primary_text(&mut self) -> Option<String> {
        use arboard::{GetExtLinux, LinuxClipboardKind};
        self.clipboard().and_then(|clipboard| {
            clipboard
                .get()
                .clipboard(LinuxClipboardKind::Primary)
                .text()
                .ok()
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn primary_text(&mut self) -> Option<String> {
        None
    }

    fn paste_primary(&mut self, pane: PaneId) {
        if let Some(text) = self.primary_text() {
            self.paste_text_into(pane, &text);
        }
    }

    fn scroll_active(&mut self, to_top: bool) {
        if let Some(pane) = self.active_pane()
            && let Some(terminal) = self.terminals.get_mut(&pane)
        {
            if to_top {
                terminal.scroll_to_top();
            } else {
                terminal.scroll_to_bottom();
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let mut copy = false;
        let mut paste = false;
        let mut quit = false;
        let mut zoom = 0_i8;
        let mut reset_zoom = false;
        let mut new_tab = false;
        let mut close_pane = false;
        let mut split_right = false;
        let mut split_down = false;
        let mut focus_direction = None;
        let mut next_tab = false;
        let mut previous_tab = false;
        let mut rename = false;
        let mut shortcuts = false;
        let mut next_attention = false;
        let mut settings = false;

        let input_blocked = self.renaming.is_some()
            || self.show_shortcuts
            || self.show_about
            || egui::Popup::is_any_open(ctx);

        ctx.input_mut(|input| {
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::C) {
                copy = true;
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::V) {
                paste = true;
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Q) {
                quit = true;
            }
            if input.consume_key(Modifiers::NONE, Key::F1) {
                shortcuts = true;
            }
            if input.consume_key(Modifiers::CTRL, Key::Plus)
                || input.consume_key(Modifiers::CTRL, Key::Equals)
            {
                zoom = 1;
            }
            if input.consume_key(Modifiers::CTRL, Key::Minus) {
                zoom = -1;
            }
            if input.consume_key(Modifiers::CTRL, Key::Num0) {
                reset_zoom = true;
            }

            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::T) {
                new_tab = true;
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::W) {
                close_pane = true;
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::D) {
                split_right = true;
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::B) {
                split_down = true;
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::ALT, Key::ArrowLeft) {
                focus_direction = Some(FocusDirection::Left);
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::ALT, Key::ArrowRight) {
                focus_direction = Some(FocusDirection::Right);
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::ALT, Key::ArrowUp) {
                focus_direction = Some(FocusDirection::Up);
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::ALT, Key::ArrowDown) {
                focus_direction = Some(FocusDirection::Down);
            }
            // Shift primero: `matches_logically` ignora Shift en el patrón.
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab) {
                previous_tab = true;
            } else if input.consume_key(Modifiers::CTRL, Key::Tab) {
                next_tab = true;
            }
            if input.consume_key(Modifiers::NONE, Key::F2) {
                rename = true;
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::A) {
                next_attention = true;
            }
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::S) {
                self.show_stats = !self.show_stats;
            }
            if input.consume_key(Modifiers::CTRL, Key::Comma) {
                settings = true;
            }
        });

        if quit {
            self.save_now(ctx);
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if new_tab {
            self.commit_rename();
            self.create_tab(ctx);
        }
        if close_pane {
            self.close_focused_pane();
        }
        if split_right {
            self.commit_rename();
            self.split_focused(ctx, SplitDirection::Row);
        }
        if split_down {
            self.commit_rename();
            self.split_focused(ctx, SplitDirection::Column);
        }
        if let Some(direction) = focus_direction {
            self.focus_in_direction(direction);
        }
        if next_tab {
            self.cycle_tab(1);
        }
        if previous_tab {
            self.cycle_tab(-1);
        }
        if rename && let Some(tab_id) = self.workspace.active_tab {
            self.start_rename(tab_id);
        }
        if next_attention {
            self.next_attention();
        }
        if settings {
            self.show_settings = true;
        }

        if copy && !input_blocked {
            self.copy_screen(ctx);
        }
        if paste && !input_blocked {
            self.paste_clipboard();
        }
        if shortcuts {
            self.show_shortcuts = true;
        }
        if zoom > 0 {
            self.set_font_size(self.font_size + 1.0);
        } else if zoom < 0 {
            self.set_font_size(self.font_size - 1.0);
        }
        if reset_zoom {
            self.set_font_size(DEFAULT_FONT_SIZE);
        }
    }

    fn apply_action(&mut self, ctx: &egui::Context, action: TabAction) {
        match action {
            TabAction::None => {}
            TabAction::New => {
                self.commit_rename();
                self.create_tab(ctx);
            }
            TabAction::Select(tab_id) => {
                self.commit_rename();
                self.workspace.set_active_tab(tab_id);
            }
            TabAction::Close(tab_id) => self.close_tab(tab_id),
            TabAction::StartRename(tab_id) => self.start_rename(tab_id),
        }
    }

    fn sync_title(&mut self, ctx: &egui::Context) {
        let title = match self.workspace.active_tab() {
            Some(tab) => format!("{APP_DISPLAY_NAME} — {}", tab.name),
            None => APP_DISPLAY_NAME.to_owned(),
        };
        if title != self.last_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
    }

    fn draw_active_tab(&mut self, ui: &mut egui::Ui, allow_input: bool) {
        let Some(tab_id) = self.workspace.active_tab else {
            self.pane_rects.clear();
            return;
        };
        let Some(tab) = self.workspace.tab(tab_id) else {
            self.pane_rects.clear();
            return;
        };

        let layout = tab.layout.clone();
        let focused = tab.focused_pane;
        let viewport = ui.available_rect_before_wrap();
        if viewport.width() <= 0.0 || viewport.height() <= 0.0 {
            return;
        }
        ui.painter()
            .rect_filled(viewport, CornerRadius::ZERO, theme::BG);

        let font_id = FontId::monospace(self.font_size);
        let (cell_w, row_h) = ui
            .ctx()
            .fonts_mut(|fonts| (fonts.glyph_width(&font_id, 'M'), fonts.row_height(&font_id)));
        if cell_w <= 0.0 || row_h <= 0.0 {
            return;
        }

        let metrics = Metrics {
            divider: DIVIDER_HIT_PX,
            min_width: MIN_PANE_COLS as f32 * cell_w,
            min_height: MIN_PANE_ROWS as f32 * row_h,
        };
        let geometry = compute_layout(&layout, to_core_rect(viewport), &metrics);

        self.pane_rects.clear();
        let mut clicked_pane = None;
        let mut pending_primary: Option<String> = None;
        let mut pending_middle: Option<PaneId> = None;
        let mut pending_context: Option<(PaneId, PaneAction)> = None;

        for pane in &geometry.panes {
            let rect = to_egui_rect(pane.rect).shrink(3.0);
            self.pane_rects.push((pane.pane, rect));
            let is_focused = focused == Some(pane.pane);

            if let Some(terminal) = self.terminals.get_mut(&pane.pane) {
                let tokens = self
                    .workspace
                    .settings
                    .show_token_usage
                    .then(|| self.session_usage.get(&terminal.session).copied())
                    .flatten();
                let outcome = draw_pane(
                    ui,
                    pane.pane,
                    rect,
                    terminal,
                    is_focused,
                    allow_input,
                    PaneRenderOptions {
                        dismiss_on_input: self.workspace.settings.dismiss_attention_on_input,
                        tokens,
                    },
                );
                if outcome.selection_finished
                    && let Some(text) = terminal.selected_text()
                {
                    pending_primary = Some(text);
                }
                if outcome.middle_clicked {
                    pending_middle = Some(pane.pane);
                }
                if outcome.context_opened && !is_focused {
                    clicked_pane = Some(pane.pane);
                }
                if let Some(action) = outcome.context_action {
                    pending_context = Some((pane.pane, action));
                }
                if (outcome.clicked || outcome.selection_finished) && !is_focused {
                    clicked_pane = Some(pane.pane);
                }
            } else {
                draw_missing_pane(ui, rect, is_focused);
            }
        }

        if let Some(text) = pending_primary {
            self.set_primary(&text);
        }
        if let Some(pane) = pending_middle {
            self.paste_primary(pane);
            if focused != Some(pane) {
                clicked_pane = Some(pane);
            }
        }
        if let Some((pane, action)) = pending_context {
            let ctx = ui.ctx().clone();
            self.run_pane_action(&ctx, pane, action);
        }

        let mut ratio_change = None;
        let pointer_position = ui.ctx().input(|input| input.pointer.interact_pos());
        let press_origin = ui.ctx().input(|input| input.pointer.press_origin());
        let primary_down = ui.ctx().input(|input| input.pointer.primary_down());
        let primary_pressed = ui.ctx().input(|input| input.pointer.primary_pressed());
        let popup_open = egui::Popup::is_any_open(ui.ctx());
        for divider in &geometry.dividers {
            let hit_rect = to_egui_rect(divider.rect);
            let cursor = match divider.direction {
                SplitDirection::Row => CursorIcon::ResizeHorizontal,
                SplitDirection::Column => CursorIcon::ResizeVertical,
            };
            let response = ui
                .interact(
                    hit_rect,
                    Id::unique(("divider", divider.split)),
                    Sense::drag(),
                )
                .on_hover_cursor(cursor);

            if !popup_open
                && (response.is_pointer_button_down_on()
                    || (primary_pressed
                        && press_origin.is_some_and(|position| hit_rect.contains(position))))
            {
                self.dragging_divider = Some(divider.split);
            }

            let line = match divider.direction {
                SplitDirection::Row => Rect::from_min_size(
                    Pos2::new(hit_rect.center().x - 0.5, hit_rect.top()),
                    Vec2::new(1.0, hit_rect.height()),
                ),
                SplitDirection::Column => Rect::from_min_size(
                    Pos2::new(hit_rect.left(), hit_rect.center().y - 0.5),
                    Vec2::new(hit_rect.width(), 1.0),
                ),
            };
            let active = self.dragging_divider == Some(divider.split) || response.hovered();
            ui.painter().rect_filled(
                line,
                CornerRadius::ZERO,
                if active {
                    theme::ACCENT
                } else {
                    theme::DIVIDER
                },
            );
        }

        if let Some(split) = self.dragging_divider {
            if primary_down {
                if let Some(position) = pointer_position
                    && let Some(divider) = geometry
                        .dividers
                        .iter()
                        .find(|divider| divider.split == split)
                {
                    let container = to_egui_rect(divider.container);
                    let ratio = match divider.direction {
                        SplitDirection::Row => {
                            (position.x - container.left()) / container.width().max(1.0)
                        }
                        SplitDirection::Column => {
                            (position.y - container.top()) / container.height().max(1.0)
                        }
                    };
                    ratio_change = Some((split, ratio));
                }
            } else {
                self.dragging_divider = None;
            }
        }

        if let Some(pane) = clicked_pane {
            self.commit_rename();
            if let Some(tab) = self.workspace.tab_mut(tab_id) {
                tab.focused_pane = Some(pane);
            }
        }
        if let Some((split, ratio)) = ratio_change
            && let Some(tab) = self.workspace.tab_mut(tab_id)
        {
            tab.layout.set_ratio(split, ratio);
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let tabs: Vec<(TabId, String, bool)> = self
            .workspace
            .tabs
            .iter()
            .map(|tab| {
                (
                    tab.id,
                    tab.name.clone(),
                    self.workspace.active_tab == Some(tab.id),
                )
            })
            .collect();
        let has_tab = self.workspace.active_tab.is_some();
        let has_terminal = self.active_pane().is_some();
        let multiple_tabs = tabs.len() > 1;

        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button(t("menu.file"), |ui| {
                if ui
                    .add(Button::new(t("menu.new_tab")).shortcut_text("Ctrl+Shift+T"))
                    .clicked()
                {
                    self.commit_rename();
                    self.create_tab(&ctx);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_tab,
                        Button::new(t("menu.rename_tab")).shortcut_text("F2"),
                    )
                    .clicked()
                {
                    if let Some(tab_id) = self.workspace.active_tab {
                        self.start_rename(tab_id);
                    }
                    ui.close();
                }
                if ui
                    .add_enabled(has_tab, Button::new(t("menu.close_tab")))
                    .clicked()
                {
                    if let Some(tab_id) = self.workspace.active_tab {
                        self.close_tab(tab_id);
                    }
                    ui.close();
                }
                ui.separator();
                if ui
                    .add(Button::new(t("menu.quit")).shortcut_text("Ctrl+Shift+Q"))
                    .clicked()
                {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    ui.close();
                }
            });

            ui.menu_button(t("menu.edit"), |ui| {
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.copy_screen")).shortcut_text("Ctrl+Shift+C"),
                    )
                    .clicked()
                {
                    self.copy_screen(&ctx);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.paste")).shortcut_text("Ctrl+V"),
                    )
                    .clicked()
                {
                    self.paste_clipboard();
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        has_tab,
                        Button::new(t("menu.rename_tab")).shortcut_text("F2"),
                    )
                    .clicked()
                {
                    if let Some(tab_id) = self.workspace.active_tab {
                        self.start_rename(tab_id);
                    }
                    ui.close();
                }
                ui.separator();
                if ui.add(Button::new(t("menu.preferences"))).clicked() {
                    self.show_settings = true;
                    ui.close();
                }
            });

            ui.menu_button(t("menu.view"), |ui| {
                if ui
                    .add(Button::new(t("menu.zoom_in")).shortcut_text("Ctrl++"))
                    .clicked()
                {
                    self.set_font_size(self.font_size + 1.0);
                    ui.close();
                }
                if ui
                    .add(Button::new(t("menu.zoom_out")).shortcut_text("Ctrl+-"))
                    .clicked()
                {
                    self.set_font_size(self.font_size - 1.0);
                    ui.close();
                }
                if ui
                    .add(Button::new(t("menu.zoom_reset")).shortcut_text("Ctrl+0"))
                    .clicked()
                {
                    self.set_font_size(DEFAULT_FONT_SIZE);
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.scroll_top")).shortcut_text("Shift+Home"),
                    )
                    .clicked()
                {
                    self.scroll_active(true);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.scroll_bottom")).shortcut_text("Shift+End"),
                    )
                    .clicked()
                {
                    self.scroll_active(false);
                    ui.close();
                }
                ui.separator();
                ui.menu_button(t("menu.language"), |ui| {
                    let current = self.workspace.settings.locale;
                    for (preference, label) in [
                        (LocalePreference::System, t("language.system")),
                        (LocalePreference::En, t("language.english")),
                        (LocalePreference::Es, t("language.spanish")),
                    ] {
                        if ui.selectable_label(current == preference, label).clicked() {
                            self.workspace.settings.locale = preference;
                            crate::i18n::apply(preference);
                            self.save_now(&ctx);
                            ui.close();
                        }
                    }
                });
                if ui.add(Button::new(t("menu.statistics"))).clicked() {
                    self.show_stats = true;
                    ui.close();
                }
            });

            ui.menu_button(t("menu.panel"), |ui| {
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.split_right")).shortcut_text("Ctrl+Shift+D"),
                    )
                    .clicked()
                {
                    self.split_focused(&ctx, SplitDirection::Row);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.split_down")).shortcut_text("Ctrl+Shift+B"),
                    )
                    .clicked()
                {
                    self.split_focused(&ctx, SplitDirection::Column);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.close_pane")).shortcut_text("Ctrl+Shift+W"),
                    )
                    .clicked()
                {
                    self.close_focused_pane();
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.focus_left")).shortcut_text("Ctrl+Alt+←"),
                    )
                    .clicked()
                {
                    self.focus_in_direction(FocusDirection::Left);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.focus_right")).shortcut_text("Ctrl+Alt+→"),
                    )
                    .clicked()
                {
                    self.focus_in_direction(FocusDirection::Right);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.focus_up")).shortcut_text("Ctrl+Alt+↑"),
                    )
                    .clicked()
                {
                    self.focus_in_direction(FocusDirection::Up);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_terminal,
                        Button::new(t("menu.focus_down")).shortcut_text("Ctrl+Alt+↓"),
                    )
                    .clicked()
                {
                    self.focus_in_direction(FocusDirection::Down);
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        has_tab,
                        Button::new(t("menu.next_attention")).shortcut_text("Ctrl+Shift+A"),
                    )
                    .clicked()
                {
                    self.next_attention();
                    ui.close();
                }
            });

            ui.menu_button(t("menu.tabs"), |ui| {
                if ui
                    .add(Button::new(t("menu.new_tab")).shortcut_text("Ctrl+Shift+T"))
                    .clicked()
                {
                    self.commit_rename();
                    self.create_tab(&ctx);
                    ui.close();
                }
                if !tabs.is_empty() {
                    ui.separator();
                }
                for (tab_id, tab_name, is_active) in &tabs {
                    if ui.selectable_label(*is_active, tab_name).clicked() {
                        self.commit_rename();
                        self.workspace.set_active_tab(*tab_id);
                        ui.close();
                    }
                }
                if !tabs.is_empty() {
                    ui.separator();
                }
                if ui
                    .add_enabled(
                        multiple_tabs,
                        Button::new(t("menu.next_tab")).shortcut_text("Ctrl+Tab"),
                    )
                    .clicked()
                {
                    self.cycle_tab(1);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        multiple_tabs,
                        Button::new(t("menu.previous_tab")).shortcut_text("Ctrl+Shift+Tab"),
                    )
                    .clicked()
                {
                    self.cycle_tab(-1);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        has_tab,
                        Button::new(t("menu.rename_tab")).shortcut_text("F2"),
                    )
                    .clicked()
                {
                    if let Some(tab_id) = self.workspace.active_tab {
                        self.start_rename(tab_id);
                    }
                    ui.close();
                }
                if ui
                    .add_enabled(has_tab, Button::new(t("menu.close_tab")))
                    .clicked()
                {
                    if let Some(tab_id) = self.workspace.active_tab {
                        self.close_tab(tab_id);
                    }
                    ui.close();
                }
            });

            ui.menu_button(t("menu.help"), |ui| {
                if ui
                    .add(Button::new(t("menu.shortcuts")).shortcut_text("F1"))
                    .clicked()
                {
                    self.show_shortcuts = true;
                    ui.close();
                }
                if ui.add(Button::new(t("menu.about"))).clicked() {
                    self.show_about = true;
                    ui.close();
                }
            });
        });
    }

    fn show_dialogs(&mut self, ctx: &egui::Context) {
        if self.show_shortcuts {
            let mut open = true;
            egui::Window::new(t("shortcuts.title"))
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, -10.0))
                .default_width(460.0)
                .show(ctx, |ui| {
                    ui.label(RichText::new(t("shortcuts.note")).color(theme::DIMMED));
                    ui.add_space(8.0);
                    egui::Grid::new("shortcuts_grid")
                        .num_columns(2)
                        .spacing([24.0, 6.0])
                        .striped(true)
                        .show(ui, |ui| {
                            for (action, keys) in SHORTCUTS {
                                ui.label(t(action));
                                ui.monospace(*keys);
                                ui.end_row();
                            }
                        });
                });
            self.show_shortcuts = open;
        }

        if self.show_settings {
            let mut open = true;
            let mut settings = self.workspace.settings.clone();
            let usage_path = self.paths.usage_dir().display().to_string();
            egui::Window::new(t("settings.title"))
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, -10.0))
                .default_width(460.0)
                .show(ctx, |ui| {
                    ui.heading(t("settings.general"));
                    ui.horizontal(|ui| {
                        ui.label(t("settings.language"));
                        ui.radio_value(
                            &mut settings.locale,
                            LocalePreference::System,
                            t("language.system"),
                        );
                        ui.radio_value(
                            &mut settings.locale,
                            LocalePreference::En,
                            t("language.english"),
                        );
                        ui.radio_value(
                            &mut settings.locale,
                            LocalePreference::Es,
                            t("language.spanish"),
                        );
                    });
                    ui.checkbox(&mut settings.show_token_usage, t("settings.show_tokens"));
                    ui.separator();
                    ui.heading(t("settings.attention"));
                    ui.checkbox(&mut settings.attention_heuristics, t("settings.heuristics"));
                    ui.label(RichText::new(t("settings.heuristics_hint")).color(theme::DIMMED));
                    ui.checkbox(
                        &mut settings.dismiss_attention_on_input,
                        t("settings.dismiss_on_input"),
                    );
                    ui.separator();
                    ui.heading(t("settings.data"));
                    ui.horizontal(|ui| {
                        ui.label(t("settings.usage_retention"));
                        ui.add(
                            egui::DragValue::new(&mut settings.usage_retention_months)
                                .range(1..=120),
                        );
                    });
                    ui.label(
                        RichText::new(format!("{}: {usage_path}", t("settings.usage_path")))
                            .color(theme::DIMMED)
                            .size(11.0),
                    );
                    ui.label(
                        RichText::new(t("settings.pricing_note"))
                            .color(theme::DIMMED)
                            .size(11.0),
                    );
                });
            let locale_changed = settings.locale != self.workspace.settings.locale;
            self.workspace.settings = settings;
            if locale_changed {
                crate::i18n::apply(self.workspace.settings.locale);
            }
            self.save_now(ctx);
            self.show_settings = open;
        }

        if self.show_about {
            let mut open = true;
            egui::Window::new(t("about.title"))
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, -10.0))
                .default_width(420.0)
                .show(ctx, |ui| {
                    ui.heading("roostly");
                    ui.label(crate::i18n::t_args(
                        "about.version",
                        &[("version", env!("CARGO_PKG_VERSION"))],
                    ));
                    ui.label(t("about.stack"));
                    ui.separator();
                    ui.label(t("about.status"));
                    ui.label(t("about.daemon"));
                    ui.add_space(8.0);
                    if ui.button(t("about.view_shortcuts")).clicked() {
                        self.show_shortcuts = true;
                    }
                });
            self.show_about = open;
        }
    }

    fn sync_tab_label(&mut self, tab_id: TabId) {
        let Some(name) = self.workspace.tab(tab_id).map(|tab| tab.name.clone()) else {
            return;
        };
        let Some(panes) = self.workspace.tab(tab_id).map(Tab::pane_ids) else {
            return;
        };
        for pane in panes {
            if let Some(terminal) = self.terminals.get_mut(&pane) {
                terminal.set_label(&name);
            }
        }
    }

    fn draw_stats(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, theme::BG);
        let mut export = false;

        egui::Frame::new()
            .inner_margin(Margin::symmetric(18, 10))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("stats_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let back = ui.add(
                                Button::new(
                                    RichText::new("←")
                                        .font(crate::fonts::medium(17.0))
                                        .color(theme::DIMMED),
                                )
                                .frame(false)
                                .min_size(Vec2::new(30.0, 30.0)),
                            );
                            if back.on_hover_text(t("stats.back")).clicked() {
                                self.show_stats = false;
                            }
                            ui.add_space(2.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(t("stats.title"))
                                        .font(crate::fonts::semibold(24.0))
                                        .color(theme::FG),
                                );
                                ui.label(
                                    RichText::new(t("stats.subtitle"))
                                        .font(crate::fonts::regular(11.5))
                                        .color(theme::DIMMED),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(Button::new(
                                            RichText::new(t("stats.export"))
                                                .font(crate::fonts::medium(12.0)),
                                        ))
                                        .clicked()
                                    {
                                        export = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(t("stats.period"))
                                    .font(crate::fonts::regular(11.5))
                                    .color(theme::DIMMED),
                            );
                            ui.add_space(2.0);
                            egui::Frame::new()
                                .fill(theme::SURFACE)
                                .stroke(Stroke::new(1.0, theme::BORDER))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::same(3))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 2.0;
                                        for (period, label) in [
                                            (crate::usage::Period::Today, t("stats.today")),
                                            (crate::usage::Period::Days7, t("stats.last_7_days")),
                                            (crate::usage::Period::Days30, t("stats.last_30_days")),
                                            (crate::usage::Period::All, t("stats.all")),
                                        ] {
                                            let selected = self.stats_period == period;
                                            let button = Button::new(
                                                RichText::new(label)
                                                    .font(crate::fonts::medium(12.0))
                                                    .color(if selected {
                                                        theme::FG
                                                    } else {
                                                        theme::DIMMED
                                                    }),
                                            )
                                            .fill(if selected {
                                                theme::CARD
                                            } else {
                                                Color32::TRANSPARENT
                                            })
                                            .stroke(if selected {
                                                Stroke::new(1.0, theme::BORDER_STRONG)
                                            } else {
                                                Stroke::NONE
                                            })
                                            .corner_radius(CornerRadius::same(7))
                                            .min_size(Vec2::new(0.0, 25.0));
                                            if ui.add(button).clicked() {
                                                self.stats_period = period;
                                            }
                                        }
                                    });
                                });
                        });
                        ui.add_space(16.0);

                        let now = now_ts();
                        let filtered =
                            crate::usage::filtered(&self.usage_records, self.stats_period, now);
                        let totals = crate::usage::totals(&filtered);

                        if filtered.is_empty() {
                            stats_card(ui, |ui| {
                                ui.add_space(36.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new(t("stats.empty"))
                                            .font(crate::fonts::semibold(18.0))
                                            .color(theme::FG),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(t("stats.empty_hint"))
                                            .font(crate::fonts::regular(12.0))
                                            .color(theme::DIMMED),
                                    );
                                });
                                ui.add_space(36.0);
                            });
                        } else {
                            let gap = 10.0;
                            let card_width =
                                ((ui.available_width() - gap * 4.0 - 8.0) / 5.0).max(130.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(gap, gap);
                                kpi_card(
                                    ui,
                                    card_width,
                                    &t("stats.input"),
                                    &crate::usage::compact(totals.input),
                                    &crate::i18n::t_args(
                                        "stats.of_total",
                                        &[(
                                            "percent",
                                            &share(totals.input, totals.total()).to_string(),
                                        )],
                                    ),
                                    theme::CHART_INPUT_TEXT,
                                );
                                kpi_card(
                                    ui,
                                    card_width,
                                    &t("stats.output"),
                                    &crate::usage::compact(totals.output),
                                    &crate::i18n::t_args(
                                        "stats.of_total",
                                        &[(
                                            "percent",
                                            &share(totals.output, totals.total()).to_string(),
                                        )],
                                    ),
                                    theme::CHART_OUTPUT,
                                );
                                kpi_card(
                                    ui,
                                    card_width,
                                    &t("stats.total"),
                                    &crate::usage::compact(totals.total()),
                                    &t("stats.input_output"),
                                    theme::SUCCESS,
                                );
                                kpi_card(
                                    ui,
                                    card_width,
                                    &t("stats.sessions"),
                                    &totals.sessions.to_string(),
                                    &crate::i18n::t_args(
                                        "stats.turns_short",
                                        &[("count", &totals.turns.to_string())],
                                    ),
                                    theme::ACCENT,
                                );
                                kpi_card(
                                    ui,
                                    card_width,
                                    &t("stats.turns"),
                                    &totals.turns.to_string(),
                                    &crate::i18n::t_args(
                                        "stats.avg_tokens",
                                        &[(
                                            "value",
                                            &crate::usage::compact(
                                                totals.total() / totals.turns.max(1) as u64,
                                            ),
                                        )],
                                    ),
                                    theme::SECONDARY,
                                );
                            });
                            ui.add_space(12.0);

                            let buckets = crate::usage::daily(&filtered, self.stats_period, now);
                            if ui.available_width() >= 900.0 {
                                ui.columns(2, |columns| {
                                    stats_card(&mut columns[0], |ui| {
                                        draw_activity_card(ui, &buckets);
                                    });
                                    stats_card(&mut columns[1], |ui| {
                                        draw_heatmap_card(ui, &filtered);
                                    });
                                });
                            } else {
                                stats_card(ui, |ui| {
                                    draw_activity_card(ui, &buckets);
                                });
                                ui.add_space(12.0);
                                stats_card(ui, |ui| {
                                    draw_heatmap_card(ui, &filtered);
                                });
                            }
                            ui.add_space(12.0);

                            stats_card(ui, |ui| {
                                section_title(ui, &t("stats.by_project"));
                                ui.add_space(6.0);
                                draw_group_rows(ui, &crate::usage::by_label(&filtered));
                            });
                            ui.add_space(12.0);

                            stats_card(ui, |ui| {
                                section_title(ui, &t("stats.by_session"));
                                ui.add_space(6.0);
                                draw_session_rows(ui, &crate::usage::by_session(&filtered));
                            });
                        }

                        if let Some(status) = &self.export_status {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(status)
                                    .font(crate::fonts::regular(11.0))
                                    .color(theme::DIMMED),
                            );
                        }
                        ui.add_space(10.0);
                    });
            });

        if export {
            match crate::usage::export(
                &self.paths,
                &crate::usage::filtered(&self.usage_records, self.stats_period, now_ts()),
            ) {
                Ok(path) => {
                    self.export_status = Some(crate::i18n::t_args(
                        "stats.exported",
                        &[("path", &path.display().to_string())],
                    ));
                }
                Err(error) => {
                    self.export_status = Some(crate::i18n::t_args(
                        "stats.export_failed",
                        &[("error", &error.to_string())],
                    ));
                }
            }
        }
    }

    fn tab_badge(&self, tab_id: TabId) -> Option<(termd::AttentionKind, usize)> {
        let tab = self.workspace.tab(tab_id)?;
        let mut counts = [0_usize; 4];
        let mut working = false;
        for pane in tab.pane_ids() {
            let Some(terminal) = self.terminals.get(&pane) else {
                continue;
            };
            if matches!(terminal.activity, Some(termd::ActivityState::Working)) {
                working = true;
            }
            if let Some(state) = &terminal.attention {
                let index = match state.event.kind {
                    termd::AttentionKind::NeedsConfirmation => 0,
                    termd::AttentionKind::NeedsInput => 1,
                    termd::AttentionKind::Error => 2,
                    termd::AttentionKind::Done => 3,
                };
                counts[index] += 1;
            }
        }
        let order = [
            (0, termd::AttentionKind::NeedsConfirmation),
            (2, termd::AttentionKind::Error),
            (1, termd::AttentionKind::NeedsInput),
            (3, termd::AttentionKind::Done),
        ];
        for (index, kind) in order {
            if counts[index] > 0 {
                return Some((kind, counts[index]));
            }
        }
        working.then_some((termd::AttentionKind::NeedsInput, 0))
    }

    fn next_attention(&mut self) {
        let ids: Vec<TabId> = self.workspace.tabs.iter().map(|tab| tab.id).collect();
        let start = self
            .workspace
            .active_tab
            .and_then(|active| ids.iter().position(|id| *id == active))
            .map(|index| index + 1)
            .unwrap_or(0);
        for offset in 0..ids.len() {
            let tab_id = ids[(start + offset) % ids.len()];
            let Some(tab) = self.workspace.tab(tab_id) else {
                continue;
            };
            let Some((pane, _)) = tab.pane_ids().into_iter().find_map(|pane| {
                self.terminals
                    .get(&pane)
                    .and_then(|terminal| terminal.attention.as_ref().map(|_| (pane, terminal)))
            }) else {
                continue;
            };
            self.workspace.set_active_tab(tab_id);
            if let Some(tab) = self.workspace.tab_mut(tab_id) {
                tab.focused_pane = Some(pane);
            }
            return;
        }
        self.last_error = Some(t("attention.none"));
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui) -> TabAction {
        let mut action = TabAction::None;
        let tabs: Vec<(TabId, String, bool)> = self
            .workspace
            .tabs
            .iter()
            .map(|tab| {
                (
                    tab.id,
                    tab.name.clone(),
                    self.workspace.active_tab == Some(tab.id),
                )
            })
            .collect();
        let mut renaming = self.renaming.take();
        let mut tab_rects: Vec<(TabId, Rect)> = Vec::new();
        let mut drag_release: Option<Pos2> = None;

        if self.dragging_tab.is_some() && ui.ctx().input(|input| input.key_pressed(Key::Escape)) {
            self.dragging_tab = None;
        }

        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add_space(2.0);

            for (tab_id, tab_name, active) in tabs {
                let dragging = self.dragging_tab == Some(tab_id);
                let fill = if dragging {
                    theme::CARD_HOVER
                } else if active {
                    theme::TAB_ACTIVE
                } else {
                    theme::TAB_INACTIVE
                };
                let frame = egui::Frame::new()
                    .fill(fill)
                    .stroke(if dragging {
                        Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.7))
                    } else if active {
                        Stroke::new(1.0, theme::BORDER_STRONG)
                    } else {
                        Stroke::NONE
                    })
                    .corner_radius(CornerRadius::same(9))
                    .inner_margin(Margin::symmetric(12, 6));

                let is_renaming = renaming.as_ref().is_some_and(|state| state.tab == tab_id);
                let badge = self
                    .tab_badge(tab_id)
                    .filter(|(_, count)| !active || *count > 0);

                let response = frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if is_renaming {
                            let mut commit = None;
                            let mut cancel = false;
                            if let Some(state) = renaming.as_mut() {
                                let mut output = TextEdit::singleline(&mut state.buffer)
                                    .desired_width(120.0)
                                    .margin(Margin::symmetric(2, 1))
                                    .show(ui);
                                if state.focus {
                                    let length = state.buffer.chars().count();
                                    output.state.cursor.set_char_range(Some(CCursorRange::two(
                                        CCursor::new(0),
                                        CCursor::new(length),
                                    )));
                                    output.state.store(ui.ctx(), output.response.id);
                                    output.response.request_focus();
                                    state.focus = false;
                                }
                                if ui.input(|input| input.key_pressed(Key::Escape)) {
                                    cancel = true;
                                } else if ui.input(|input| input.key_pressed(Key::Enter)) {
                                    commit = Some(state.buffer.clone());
                                }
                            }
                            if cancel {
                                renaming = None;
                            } else if let Some(buffer) = commit {
                                self.workspace.rename_tab(tab_id, &buffer);
                                self.sync_tab_label(tab_id);
                                renaming = None;
                            }
                        } else {
                            let label = ui.add(
                                Label::new(
                                    RichText::new(&tab_name)
                                        .color(if active { theme::FG } else { theme::DIMMED })
                                        .font(if active {
                                            crate::fonts::medium(13.0)
                                        } else {
                                            crate::fonts::regular(13.0)
                                        }),
                                )
                                .sense(Sense::click_and_drag())
                                .selectable(false)
                                .truncate(),
                            );
                            if label.drag_started() {
                                self.dragging_tab = Some(tab_id);
                            }
                            if label.dragged() {
                                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                            }
                            if label.drag_stopped() && self.dragging_tab == Some(tab_id) {
                                drag_release = label.interact_pointer_pos().or_else(|| {
                                    ui.ctx().input(|input| input.pointer.interact_pos())
                                });
                            }
                            if label.clicked() {
                                action = TabAction::Select(tab_id);
                            }
                            if label.double_clicked() {
                                action = TabAction::StartRename(tab_id);
                            }
                            if label.middle_clicked() {
                                action = TabAction::Close(tab_id);
                            }

                            if let Some((kind, count)) = badge {
                                let (symbol, color, hint) = match kind {
                                    termd::AttentionKind::NeedsConfirmation => {
                                        ("?", theme::ATTENTION, t("attention.confirmation"))
                                    }
                                    termd::AttentionKind::NeedsInput if count == 0 => {
                                        ("*", theme::ACCENT, t("attention.working"))
                                    }
                                    termd::AttentionKind::NeedsInput => {
                                        ("?", theme::ATTENTION, t("attention.input"))
                                    }
                                    termd::AttentionKind::Error => {
                                        ("!", theme::ERROR_FG, t("attention.error"))
                                    }
                                    termd::AttentionKind::Done => {
                                        ("✓", theme::SUCCESS, t("attention.done"))
                                    }
                                };
                                let text = if count > 1 {
                                    format!("{symbol} {count}")
                                } else {
                                    symbol.to_owned()
                                };
                                egui::Frame::new()
                                    .fill(color)
                                    .corner_radius(CornerRadius::same(7))
                                    .inner_margin(Margin::symmetric(4, 0))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(text)
                                                .color(theme::BG)
                                                .size(11.0)
                                                .strong(),
                                        )
                                        .on_hover_text(hint);
                                    });
                            }

                            let (close_rect, close_response) =
                                ui.allocate_exact_size(Vec2::splat(14.0), Sense::click());
                            let show_close = active || label.hovered() || close_response.hovered();
                            if show_close {
                                ui.painter().text(
                                    close_rect.center(),
                                    Align2::CENTER_CENTER,
                                    "×",
                                    FontId::proportional(14.0),
                                    if close_response.hovered() {
                                        theme::FG
                                    } else {
                                        theme::DIMMED
                                    },
                                );
                                if close_response.clicked() {
                                    action = TabAction::Close(tab_id);
                                }
                            }
                        }
                    });
                });

                tab_rects.push((tab_id, response.response.rect));

                response.response.container_context_menu(|ui| {
                    ui.set_min_width(190.0);
                    if ui
                        .add(Button::new(t("menu.new_tab")).shortcut_text("Ctrl+Shift+T"))
                        .clicked()
                    {
                        action = TabAction::New;
                        ui.close();
                    }
                    if ui
                        .add(Button::new(t("menu.rename_tab")).shortcut_text("F2"))
                        .clicked()
                    {
                        action = TabAction::StartRename(tab_id);
                        ui.close();
                    }
                    ui.separator();
                    if ui.button(t("menu.close_tab")).clicked() {
                        action = TabAction::Close(tab_id);
                        ui.close();
                    }
                });

                if !active && response.response.hovered() {
                    ui.painter().rect_stroke(
                        response.response.rect,
                        CornerRadius::same(9),
                        Stroke::new(1.0, theme::BORDER_STRONG),
                        StrokeKind::Inside,
                    );
                }
            }

            ui.add_space(2.0);
            let plus = ui
                .add(
                    Button::new(RichText::new("+").size(18.0).color(theme::DIMMED))
                        .frame(false)
                        .min_size(Vec2::new(30.0, 30.0)),
                )
                .on_hover_text(format!("{} (Ctrl+Shift+T)", t("menu.new_tab")));
            if plus.clicked() {
                action = TabAction::New;
            }
        });

        if let Some(dragged) = self.dragging_tab
            && drag_release.is_none()
            && let Some(pointer) = ui.ctx().input(|input| input.pointer.interact_pos())
            && let Some((_, anchor)) = tab_rects.first()
            && pointer.y >= anchor.top() - 12.0
            && pointer.y <= anchor.bottom() + 12.0
        {
            let index = tab_drop_index(&tab_rects, dragged, pointer.x);
            if let Some(x) = tab_insert_x(&tab_rects, dragged, index) {
                ui.painter().rect_filled(
                    Rect::from_min_size(
                        Pos2::new(x - 1.0, anchor.top() - 2.0),
                        Vec2::new(2.0, anchor.height() + 4.0),
                    ),
                    CornerRadius::same(1),
                    theme::ACCENT,
                );
            }
        }

        if let Some(position) = drag_release {
            let within = tab_rects.iter().any(|(_, rect)| {
                position.y >= rect.top() - 12.0 && position.y <= rect.bottom() + 12.0
            });
            if within && let Some(dragged) = self.dragging_tab.take() {
                let index = tab_drop_index(&tab_rects, dragged, position.x);
                self.move_tab(dragged, index);
                self.save_now(ui.ctx());
                action = TabAction::Select(dragged);
            } else {
                self.dragging_tab = None;
            }
        } else if self.dragging_tab.is_some()
            && !ui.ctx().input(|input| input.pointer.primary_down())
        {
            self.dragging_tab = None;
        }

        let rect = ui.max_rect();
        ui.painter().rect_filled(
            Rect::from_min_size(
                Pos2::new(rect.left(), rect.bottom() - 1.0),
                Vec2::new(rect.width(), 1.0),
            ),
            CornerRadius::ZERO,
            theme::BORDER,
        );

        self.renaming = renaming;
        action
    }

    fn move_tab(&mut self, tab_id: TabId, index: usize) {
        let Some(current) = self.workspace.tabs.iter().position(|tab| tab.id == tab_id) else {
            return;
        };
        reorder_tabs(&mut self.workspace.tabs, current, index);
    }
}

impl eframe::App for RoostlyApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        if ctx.input(|input| input.viewport().close_requested()) {
            self.save_now(&ctx);
        }

        let mut new_attention = false;
        for terminal in self.terminals.values_mut() {
            let had_attention = terminal.attention.is_some();
            let usage = terminal.feed();
            terminal.detect_heuristic_attention(self.workspace.settings.attention_heuristics);
            if !had_attention && terminal.attention.is_some() {
                new_attention = true;
            }
            for event in usage {
                if let termd::AgentEventKind::Usage(usage) = event.kind {
                    let record = termd::UsageRecord {
                        id: event.event_id,
                        timestamp: event.timestamp,
                        session: event.session,
                        label: terminal.meta.label.clone(),
                        input_tokens: usage.input_tokens,
                        output_tokens: usage.output_tokens,
                        model: usage.model,
                        source: event.source.name,
                    };
                    if !self.usage_records.iter().any(|item| item.id == record.id) {
                        let entry = self.session_usage.entry(record.session).or_default();
                        entry.0 = entry.0.saturating_add(record.input_tokens);
                        entry.1 = entry.1.saturating_add(record.output_tokens);
                        self.usage_records.push(record);
                    }
                }
            }
        }
        if new_attention && !ctx.input(|input| input.viewport().focused.unwrap_or(true)) {
            ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
        }
        self.recover_disconnected(&ctx);
        self.handle_shortcuts(&ctx);

        // Si había una edición de nombre al empezar el frame, no dejamos que
        // la tecla que la termina (Enter/Esc) llegue a la shell.
        let editing_at_start = self.renaming.is_some();
        let mut action = TabAction::None;
        let mut dismiss_error = false;

        if let Some(error) = self.last_error.clone() {
            egui::Panel::bottom("roostly_error")
                .exact_size(30.0)
                .frame(
                    egui::Frame::new()
                        .fill(theme::ERROR_BG)
                        .inner_margin(Margin::symmetric(10, 6)),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            theme::ERROR_FG,
                            crate::i18n::t_args("error.notice", &[("message", &error)]),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("×").clicked() {
                                dismiss_error = true;
                            }
                        });
                    });
                });
        }

        egui::Panel::top("roostly_menu")
            .exact_size(32.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::MENU_BG)
                    .inner_margin(Margin::symmetric(10, 3)),
            )
            .show(ui, |ui| {
                self.menu_bar(ui);
            });

        egui::Panel::top("roostly_tabs")
            .exact_size(46.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::TABBAR_BG)
                    .inner_margin(Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| {
                action = self.tab_bar(ui);
            });

        self.apply_action(&ctx, action);
        if dismiss_error {
            self.last_error = None;
        }
        self.sync_title(&ctx);

        let menus_open = egui::Popup::is_any_open(&ctx);
        let allow_input = !editing_at_start
            && self.renaming.is_none()
            && !menus_open
            && !self.show_shortcuts
            && !self.show_about;
        let mut create_tab = false;

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG))
            .show(ui, |ui| {
                if self.show_stats {
                    self.draw_stats(ui);
                } else if self.workspace.active_tab.is_some() {
                    self.draw_active_tab(ui, allow_input);
                } else {
                    create_tab =
                        draw_empty_state(ui, &t("empty.no_tabs"), &t("empty.no_tabs_subtitle"));
                }
            });

        if create_tab {
            self.create_tab(&ctx);
        }

        self.show_dialogs(&ctx);
        self.maybe_save(&ctx);
    }
}

const SHORTCUTS: &[(&str, &str)] = &[
    ("shortcuts.new_tab", "Ctrl+Shift+T"),
    ("shortcuts.close_tab", "×"),
    ("shortcuts.rename_tab", "F2 / double click"),
    ("shortcuts.next_tab", "Ctrl+Tab"),
    ("shortcuts.previous_tab", "Ctrl+Shift+Tab"),
    ("shortcuts.split_right", "Ctrl+Shift+D"),
    ("shortcuts.split_down", "Ctrl+Shift+B"),
    ("shortcuts.close_pane", "Ctrl+Shift+W"),
    ("shortcuts.focus_panes", "Ctrl+Alt+arrows"),
    ("shortcuts.next_attention", "Ctrl+Shift+A"),
    ("shortcuts.copy", "Ctrl+Shift+C"),
    ("shortcuts.paste", "Ctrl+V / Ctrl+Shift+V"),
    ("shortcuts.zoom", "Ctrl++ / Ctrl+- / Ctrl+0"),
    ("shortcuts.scrollback", "Wheel / Shift+PgUp/PgDn"),
    ("shortcuts.scroll_edges", "Shift+Home / Shift+End"),
    ("shortcuts.shortcuts", "F1"),
    ("shortcuts.quit", "Ctrl+Shift+Q"),
];

fn stats_card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, add);
}

fn kpi_card(
    ui: &mut egui::Ui,
    width: f32,
    label: &str,
    value: &str,
    detail: &str,
    accent: Color32,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 96.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(12), theme::CARD);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Inside,
    );
    painter.text(
        Pos2::new(rect.left() + 14.0, rect.top() + 12.0),
        Align2::LEFT_TOP,
        label,
        crate::fonts::regular(11.0),
        theme::DIMMED,
    );
    painter.text(
        Pos2::new(rect.left() + 14.0, rect.top() + 33.0),
        Align2::LEFT_TOP,
        value,
        crate::fonts::semibold(25.0),
        theme::FG,
    );
    painter.text(
        Pos2::new(rect.left() + 14.0, rect.bottom() - 13.0),
        Align2::LEFT_BOTTOM,
        detail,
        crate::fonts::regular(10.5),
        accent,
    );
}

fn share(part: u64, total: u64) -> u64 {
    part.saturating_mul(100).checked_div(total).unwrap_or(0)
}

fn section_title(ui: &mut egui::Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .font(crate::fonts::semibold(15.0))
            .color(theme::FG),
    );
}

fn usage_bar(ui: &mut egui::Ui, input: u64, output: u64, max: u64) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(3), theme::SURFACE);

    let total = input.saturating_add(output);
    if total > 0 && max > 0 {
        let width = rect.width() * (total as f32 / max as f32);
        let input_width = width * input as f32 / total as f32;
        let input_rect = Rect::from_min_size(rect.min, Vec2::new(input_width, rect.height()));
        let output_rect = Rect::from_min_size(
            Pos2::new(rect.left() + input_width, rect.top()),
            Vec2::new((width - input_width).max(0.0), rect.height()),
        );
        painter.rect_filled(input_rect, CornerRadius::same(3), theme::CHART_INPUT);
        painter.rect_filled(output_rect, CornerRadius::same(3), theme::CHART_OUTPUT);
    }
    response
}

fn draw_activity_card(ui: &mut egui::Ui, buckets: &[crate::usage::DayBucket]) {
    let active_days = buckets.iter().filter(|bucket| bucket.total() > 0).count();
    let total: u64 = buckets.iter().map(crate::usage::DayBucket::total).sum();
    let per_day = if active_days == 0 {
        0
    } else {
        total / active_days as u64
    };
    let summary = format!(
        "{} · {}",
        crate::i18n::t_args(
            "stats.days_with_agents",
            &[
                ("active", &active_days.to_string()),
                ("total", &buckets.len().to_string()),
            ],
        ),
        crate::i18n::t_args(
            "stats.per_day",
            &[("value", &crate::usage::compact(per_day))],
        ),
    );
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(t("stats.tokens_by_day").to_uppercase())
                .font(crate::fonts::medium(10.5))
                .color(theme::CHART_INPUT_TEXT),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(summary)
                    .font(crate::fonts::regular(10.5))
                    .color(theme::DIMMED),
            );
        });
    });
    ui.add_space(12.0);
    draw_activity_chart(ui, buckets);
}

fn draw_heatmap_card(ui: &mut egui::Ui, records: &[&termd::UsageRecord]) {
    let heat = crate::usage::weekly(records);
    let weekday_names = t("stats.weekdays");
    let weekdays: Vec<&str> = weekday_names
        .split(',')
        .map(str::trim)
        .filter(|day| !day.is_empty())
        .collect();
    let summary = heat
        .peak
        .and_then(|(day, hour)| {
            weekdays.get(day).map(|name| {
                crate::i18n::t_args(
                    "stats.most_active",
                    &[("day", name), ("hour", &hour.to_string())],
                )
            })
        })
        .unwrap_or_default();

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(t("stats.when_they_work").to_uppercase())
                .font(crate::fonts::medium(10.5))
                .color(theme::CHART_INPUT_TEXT),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(summary)
                    .font(crate::fonts::regular(10.5))
                    .color(theme::DIMMED),
            );
        });
    });
    ui.add_space(12.0);

    let height = 148.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let painter = ui.painter_at(rect);
    let label_width = 18.0;
    let footer = 18.0;
    let grid = Rect::from_min_max(
        Pos2::new(rect.left() + label_width, rect.top()),
        Pos2::new(rect.right(), rect.bottom() - footer),
    );
    let cell_w = grid.width() / 24.0;
    let cell_h = grid.height() / 7.0;
    let font = crate::fonts::regular(9.0);

    for day in 0..7 {
        let label = weekdays
            .get(day)
            .and_then(|name| name.chars().next())
            .map(|ch| ch.to_uppercase().to_string())
            .unwrap_or_default();
        painter.text(
            Pos2::new(rect.left(), grid.top() + cell_h * (day as f32 + 0.5)),
            Align2::LEFT_CENTER,
            label,
            font.clone(),
            theme::DIMMED,
        );
        for hour in 0..24 {
            let value = heat.cells[day][hour];
            let cell = Rect::from_min_size(
                Pos2::new(
                    grid.left() + cell_w * hour as f32,
                    grid.top() + cell_h * day as f32,
                ),
                Vec2::new(cell_w, cell_h),
            )
            .shrink2(Vec2::splat(1.0));
            painter.rect_filled(cell, CornerRadius::same(2), heat_color(value, heat.max));
            if value > 0 {
                let day_name = weekdays.get(day).copied().unwrap_or_default();
                ui.interact(cell, Id::unique(("stats_heat", day, hour)), Sense::hover())
                    .on_hover_text(format!(
                        "{} {:02}:00 · {} {}",
                        day_name,
                        hour,
                        crate::usage::compact(value),
                        t("stats.tokens").to_lowercase(),
                    ));
            }
        }
    }

    for hour in [0_usize, 6, 12, 18] {
        painter.text(
            Pos2::new(grid.left() + cell_w * (hour as f32 + 0.5), rect.bottom()),
            Align2::CENTER_BOTTOM,
            hour.to_string(),
            font.clone(),
            theme::DIMMED,
        );
    }

    let less = t("stats.less");
    let more = t("stats.more");
    let less_galley = painter.layout_no_wrap(less, font.clone(), theme::DIMMED);
    let more_galley = painter.layout_no_wrap(more, font.clone(), theme::DIMMED);
    let block = 7.0;
    let gap = 2.0;
    let blocks_width = block * 5.0 + gap * 4.0;
    let legend_width = less_galley.size().x + 6.0 + blocks_width + 6.0 + more_galley.size().x;
    let mut x = rect.right() - legend_width;
    let y = rect.bottom() - 6.0;
    let less_width = less_galley.size().x;
    painter.galley(
        Pos2::new(x, y - less_galley.size().y * 0.5),
        less_galley,
        theme::DIMMED,
    );
    x += less_width + 6.0;
    for index in 0..5 {
        let block_rect = Rect::from_min_size(
            Pos2::new(x + index as f32 * (block + gap), y - block * 0.5),
            Vec2::splat(block),
        );
        painter.rect_filled(
            block_rect,
            CornerRadius::same(1),
            heat_level(index as f32 / 4.0),
        );
    }
    x += blocks_width + 6.0;
    painter.galley(
        Pos2::new(x, y - more_galley.size().y * 0.5),
        more_galley,
        theme::DIMMED,
    );
}

fn heat_level(level: f32) -> Color32 {
    let t = level.clamp(0.0, 1.0).powf(0.55);
    let low = [0x23_u8, 0x27, 0x2f];
    let high = [0xd6_u8, 0xd6, 0xd6];
    let mix =
        |index: usize| (low[index] as f32 + (high[index] as f32 - low[index] as f32) * t) as u8;
    Color32::from_rgb(mix(0), mix(1), mix(2))
}

fn heat_color(value: u64, max: u64) -> Color32 {
    if value == 0 {
        theme::BG
    } else {
        heat_level(value as f32 / max.max(1) as f32)
    }
}

fn draw_activity_chart(ui: &mut egui::Ui, buckets: &[crate::usage::DayBucket]) {
    let height = 156.0;
    let bottom_pad = 20.0;
    let left_pad = 74.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let painter = ui.painter_at(rect);
    let chart = Rect::from_min_max(
        Pos2::new(rect.left() + left_pad, rect.top() + 4.0),
        Pos2::new(rect.right(), rect.bottom() - bottom_pad),
    );
    let max_input = buckets
        .iter()
        .map(|bucket| bucket.input)
        .max()
        .unwrap_or(0)
        .max(1);
    let max_output = buckets
        .iter()
        .map(|bucket| bucket.output)
        .max()
        .unwrap_or(0)
        .max(1);

    for step in 0..=3 {
        let y = chart.bottom() - chart.height() * step as f32 / 3.0;
        painter.line_segment(
            [Pos2::new(chart.left(), y), Pos2::new(chart.right(), y)],
            Stroke::new(
                1.0,
                if step == 0 {
                    theme::BORDER
                } else {
                    theme::BORDER.gamma_multiply(0.45)
                },
            ),
        );
    }

    let n = buckets.len().max(1);
    let slot = chart.width() / n as f32;
    let bar_width = (slot * 0.52).clamp(5.0, 28.0);

    for (index, bucket) in buckets.iter().enumerate() {
        let center = chart.left() + slot * (index as f32 + 0.5);
        let x = center - bar_width * 0.5;
        let input_height = chart.height() * bucket.input as f32 / max_input as f32;
        let output_height = chart.height() * bucket.output as f32 / max_output as f32 * 0.42;
        let bottom = chart.bottom();
        let rounded_top = CornerRadius {
            nw: 2,
            ne: 2,
            sw: 0,
            se: 0,
        };

        if input_height > 0.0 {
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(x, bottom - input_height),
                    Pos2::new(x + bar_width, bottom),
                ),
                rounded_top,
                theme::CHART_INPUT,
            );
        }
        if output_height > 0.0 {
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(x, bottom - output_height),
                    Pos2::new(x + bar_width, bottom),
                ),
                rounded_top,
                theme::CHART_OUTPUT,
            );
        }

        let total = bucket.total();
        if total > 0 {
            ui.interact(
                Rect::from_min_max(
                    Pos2::new(x - slot * 0.25, chart.top()),
                    Pos2::new(x + bar_width + slot * 0.25, chart.bottom()),
                ),
                Id::unique(("stats_bar", bucket.day)),
                Sense::hover(),
            )
            .on_hover_text(format!(
                "{}\n{} {} · {} {}",
                crate::usage::day_label(bucket.day),
                t("stats.input_short"),
                crate::usage::compact(bucket.input),
                t("stats.output_short"),
                crate::usage::compact(bucket.output),
            ));
        }

        let show_label = n <= 8 || index == 0 || index == n / 2 || index + 1 == n;
        if show_label {
            let label = if index + 1 == n {
                t("stats.today_short")
            } else {
                crate::usage::day_label(bucket.day)
            };
            painter.text(
                Pos2::new(center, rect.bottom()),
                Align2::CENTER_BOTTOM,
                label,
                crate::fonts::regular(9.5),
                theme::DIMMED,
            );
        }
    }

    painter.text(
        Pos2::new(rect.left(), chart.top()),
        Align2::LEFT_TOP,
        format!(
            "{} {}",
            crate::usage::compact(max_input),
            t("stats.input_lower")
        ),
        crate::fonts::regular(10.0),
        theme::CHART_INPUT_TEXT,
    );
    painter.text(
        Pos2::new(rect.left(), chart.bottom() - 2.0),
        Align2::LEFT_BOTTOM,
        format!(
            "{} {}",
            crate::usage::compact(max_output),
            t("stats.output_lower")
        ),
        crate::fonts::regular(10.0),
        theme::CHART_OUTPUT,
    );
}

fn draw_group_rows(ui: &mut egui::Ui, groups: &[crate::usage::Group]) {
    if groups.is_empty() {
        ui.label(
            RichText::new(t("stats.no_activity"))
                .font(crate::fonts::regular(12.0))
                .color(theme::DIMMED),
        );
        return;
    }
    let max = groups.iter().map(|group| group.total()).max().unwrap_or(1);
    for (index, group) in groups.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.add(
                Label::new(
                    RichText::new(&group.label)
                        .font(crate::fonts::medium(12.5))
                        .color(theme::FG),
                )
                .truncate(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(crate::usage::compact(group.total()))
                        .font(crate::fonts::medium(11.5))
                        .color(theme::FG),
                );
            });
        });
        usage_bar(ui, group.input, group.output, max).on_hover_text(format!(
            "{} {} · {} {}\n{} {} · {} {}",
            t("stats.input_short"),
            crate::usage::compact(group.input),
            t("stats.output_short"),
            crate::usage::compact(group.output),
            t("stats.sessions"),
            group.sessions,
            t("stats.turns"),
            group.turns,
        ));
        if index + 1 < groups.len() {
            ui.add_space(8.0);
        }
    }
}

fn draw_session_rows(ui: &mut egui::Ui, sessions: &[(String, crate::usage::Group)]) {
    if sessions.is_empty() {
        ui.label(
            RichText::new(t("stats.no_activity"))
                .font(crate::fonts::regular(12.0))
                .color(theme::DIMMED),
        );
        return;
    }
    let max = sessions
        .iter()
        .map(|(_, group)| group.total())
        .max()
        .unwrap_or(1);
    for (index, (session, group)) in sessions.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.add(
                Label::new(
                    RichText::new(&group.label)
                        .font(crate::fonts::medium(12.5))
                        .color(theme::FG),
                )
                .truncate(),
            );
            ui.label(
                RichText::new(&session[..8.min(session.len())])
                    .font(FontId::monospace(9.5))
                    .color(theme::DIMMED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(crate::usage::compact(group.total()))
                        .font(crate::fonts::medium(11.5))
                        .color(theme::FG),
                );
            });
        });
        usage_bar(ui, group.input, group.output, max).on_hover_text(format!(
            "{} {} · {} {}\n{} {}",
            t("stats.input_short"),
            crate::usage::compact(group.input),
            t("stats.output_short"),
            crate::usage::compact(group.output),
            t("stats.turns"),
            group.turns,
        ));
        if index + 1 < sessions.len() {
            ui.add_space(8.0);
        }
    }
}

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn default_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())
}

fn to_core_rect(rect: Rect) -> CoreRect {
    CoreRect::new(rect.left(), rect.top(), rect.width(), rect.height())
}

fn to_egui_rect(rect: CoreRect) -> Rect {
    Rect::from_min_size(Pos2::new(rect.x, rect.y), Vec2::new(rect.w, rect.h))
}

fn draw_missing_pane(ui: &mut egui::Ui, rect: Rect, focused: bool) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(10), theme::SURFACE);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        t("empty.no_terminal"),
        FontId::proportional(13.0),
        theme::DIMMED,
    );
    painter.rect_stroke(
        rect.shrink(0.5),
        CornerRadius::same(10),
        Stroke::new(
            1.0,
            if focused {
                theme::ACCENT
            } else {
                theme::BORDER
            },
        ),
        StrokeKind::Inside,
    );
}

struct PaneRenderOptions {
    dismiss_on_input: bool,
    tokens: Option<(u64, u64)>,
}

#[derive(Clone, Copy)]
enum PaneAction {
    Copy,
    Paste,
    SelectAll(u16, u16),
    NewTab,
    Split(SplitDirection),
    ClosePane(PaneId),
    Preferences,
    Statistics,
}

#[derive(Default)]
struct PaneOutcome {
    clicked: bool,
    selection_finished: bool,
    middle_clicked: bool,
    context_opened: bool,
    context_action: Option<PaneAction>,
}

fn draw_pane(
    ui: &mut egui::Ui,
    pane_id: PaneId,
    rect: Rect,
    terminal: &mut Terminal,
    focused: bool,
    allow_input: bool,
    options: PaneRenderOptions,
) -> PaneOutcome {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return PaneOutcome::default();
    }

    let response = ui.interact(rect, Id::unique(("pane", pane_id)), Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(10), theme::SURFACE);
    painter.rect_stroke(
        rect.shrink(0.5),
        CornerRadius::same(10),
        Stroke::new(
            if focused { 1.5 } else { 1.0 },
            if focused {
                theme::ACCENT
            } else {
                theme::BORDER
            },
        ),
        StrokeKind::Inside,
    );

    if focused && allow_input {
        response.request_focus();
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                response.id,
                EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        });
    }

    let font_id = FontId::monospace(terminal.font_size);
    let (cell_w, row_h) = ui
        .ctx()
        .fonts_mut(|fonts| (fonts.glyph_width(&font_id, 'M'), fonts.row_height(&font_id)));
    if cell_w <= 0.0 || row_h <= 0.0 {
        return PaneOutcome::default();
    }

    let inner = rect.shrink2(Vec2::new(10.0, 8.0));
    if inner.width() < cell_w || inner.height() < row_h {
        return PaneOutcome::default();
    }

    let cols = ((inner.width() / cell_w).floor() as u16).max(1);
    let rows = ((inner.height() / row_h).floor() as u16).max(1);
    terminal.resize(rows, cols);
    let pointer = ui.ctx().input(|input| input.pointer.interact_pos());

    if response.hovered() {
        let delta = ui.ctx().input(|input| input.smooth_scroll_delta.y);
        if delta != 0.0 {
            let modifiers = ui.ctx().input(|input| input.modifiers);
            let cell = pointer
                .map(|position| cell_at_clamped(position, inner, cell_w, row_h, rows, cols))
                .unwrap_or((0, 0));
            terminal.scroll_wheel(delta, row_h, cell, modifiers);
        }
    }

    let press_origin = ui.ctx().input(|input| input.pointer.press_origin());
    let mut selection_finished = false;
    if response.drag_started()
        && let Some(cell) = press_origin
            .or(pointer)
            .and_then(|position| cell_at(position, inner, cell_w, row_h, rows, cols))
    {
        terminal.begin_selection(cell);
    }
    if response.dragged()
        && let Some(position) = pointer
    {
        terminal.update_selection(cell_at_clamped(position, inner, cell_w, row_h, rows, cols));
    }
    if response.drag_stopped() {
        selection_finished = terminal.selection().is_some();
    }
    if response.triple_clicked()
        && let Some(cell) =
            pointer.and_then(|position| cell_at(position, inner, cell_w, row_h, rows, cols))
    {
        terminal.select_line(cell);
        selection_finished = true;
    } else if response.double_clicked()
        && let Some(cell) =
            pointer.and_then(|position| cell_at(position, inner, cell_w, row_h, rows, cols))
    {
        terminal.select_word(cell);
        selection_finished = true;
    }

    let middle_clicked = allow_input && response.middle_clicked() && response.hovered();

    if focused && allow_input {
        let modes = terminal.modes();
        handle_terminal_events(ui, terminal, modes, options.dismiss_on_input);
    }

    let attention = terminal.attention.clone();
    let selection = terminal.selection();
    let time = ui.ctx().input(|input| input.time);
    let blink_on = ((time * 2.0) as u64).is_multiple_of(2);
    let offset = terminal.scroll_offset;
    let screen = terminal.screen_mut();
    let cursor = screen.cursor_position();
    let cursor_visible = offset == 0 && !screen.hide_cursor();
    let show_cursor = focused && cursor_visible && blink_on;

    for row in 0..rows {
        let y = inner.top() + row as f32 * row_h;
        let mut x = inner.left();
        let mut job = LayoutJob {
            wrap: TextWrapping::no_max_width(),
            break_on_newline: false,
            ..Default::default()
        };

        for col in 0..cols {
            let Some(cell) = screen.cell(row, col) else {
                break;
            };
            if cell.is_wide_continuation() {
                continue;
            }

            let mut fg = theme::resolve(cell.fgcolor(), theme::FG);
            let mut bg = theme::resolve(cell.bgcolor(), theme::BG);
            if cell.dim() {
                fg = fg.gamma_multiply(0.65);
            }
            if cell.bold() {
                fg = theme::brighten(fg);
            }
            if cell.inverse() {
                std::mem::swap(&mut fg, &mut bg);
            }

            let is_cursor = show_cursor && row == cursor.0 && col == cursor.1;
            if is_cursor {
                std::mem::swap(&mut fg, &mut bg);
            }

            let width = if cell.is_wide() { cell_w * 2.0 } else { cell_w };
            let cell_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, row_h));
            if bg != theme::BG {
                painter.rect_filled(cell_rect, CornerRadius::ZERO, bg);
            }
            if selection.is_some_and(|selection| selection.contains(row, col)) {
                painter.rect_filled(cell_rect, CornerRadius::ZERO, theme::SELECTION);
            }

            let text = cell.contents();
            let text = if text.is_empty() { " " } else { text };
            let format = TextFormat {
                font_id: font_id.clone(),
                color: fg,
                background: Color32::TRANSPARENT,
                italics: cell.italic(),
                underline: if cell.underline() {
                    Stroke::new(1.0, fg)
                } else {
                    Stroke::NONE
                },
                line_height: Some(row_h),
                valign: Align::Center,
                ..Default::default()
            };
            job.append(text, 0.0, format);
            x += width;
        }

        if !job.text.is_empty() {
            let galley = ui.ctx().fonts_mut(|fonts| fonts.layout_job(job));
            painter.galley(Pos2::new(inner.left(), y), galley, theme::FG);
        }
    }

    if focused && cursor_visible {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    if let Some(state) = &attention {
        let (symbol, label, color) = match state.event.kind {
            termd::AttentionKind::NeedsConfirmation => {
                ("?", t("attention.confirmation"), theme::ATTENTION)
            }
            termd::AttentionKind::NeedsInput => ("?", t("attention.input"), theme::ATTENTION),
            termd::AttentionKind::Error => ("!", t("attention.error"), theme::ERROR_FG),
            termd::AttentionKind::Done => ("✓", t("attention.done"), theme::SUCCESS),
        };
        let max_chars = (((rect.width() - 28.0) / 6.5) as usize).max(8);
        let message = if state.event.message.trim().is_empty() {
            label.clone()
        } else {
            state
                .event
                .message
                .chars()
                .take(max_chars.saturating_sub(4))
                .collect()
        };
        let text = format!("{symbol} {message}");
        let font = crate::fonts::medium(11.5);
        let galley = painter.layout_no_wrap(text, font, color);
        let chip = Rect::from_min_size(
            Pos2::new(rect.right() - galley.size().x - 22.0, rect.top() + 10.0),
            Vec2::new(galley.size().x + 14.0, 22.0),
        );
        painter.rect_filled(chip, CornerRadius::same(6), theme::CARD);
        painter.rect_stroke(
            chip,
            CornerRadius::same(6),
            Stroke::new(1.0, color.gamma_multiply(0.45)),
            StrokeKind::Inside,
        );
        painter.galley(
            Pos2::new(chip.left() + 7.0, chip.top() + 4.0),
            galley,
            color,
        );
        if matches!(
            state.event.kind,
            termd::AttentionKind::NeedsConfirmation | termd::AttentionKind::NeedsInput
        ) {
            painter.rect_stroke(
                rect.shrink(1.5),
                CornerRadius::same(10),
                Stroke::new(1.5, color),
                StrokeKind::Inside,
            );
        }
    }

    if let Some(message) = terminal.overlay_text() {
        let bar_height = 34.0;
        let bar = Rect::from_min_size(
            Pos2::new(rect.left(), rect.bottom() - bar_height),
            Vec2::new(rect.width(), bar_height),
        );
        painter.rect_filled(bar, CornerRadius::ZERO, theme::OVERLAY);
        painter.text(
            bar.center(),
            Align2::CENTER_CENTER,
            message,
            FontId::proportional(13.0),
            theme::FG,
        );
    }

    if let Some((input, output)) = options.tokens
        && input.saturating_add(output) > 0
    {
        let text = format!(
            "{} {} · {} {}",
            t("stats.input_short"),
            crate::usage::compact(input),
            t("stats.output_short"),
            crate::usage::compact(output)
        );
        painter.text(
            Pos2::new(rect.right() - 10.0, rect.bottom() - 8.0),
            Align2::RIGHT_BOTTOM,
            text,
            FontId::proportional(10.0),
            theme::DIMMED,
        );
    }

    if offset > 0 {
        painter.text(
            Pos2::new(rect.right() - 10.0, rect.top() + 8.0),
            Align2::RIGHT_TOP,
            crate::i18n::t_args("scrollback.offset", &[("offset", &offset.to_string())]),
            FontId::proportional(11.0),
            theme::DIMMED,
        );
    }
    let clicked = response.clicked();
    if clicked && !response.double_clicked() && !response.triple_clicked() {
        terminal.clear_selection();
    }

    let mut context_action = None;
    let context_opened = response.secondary_clicked();
    let menu_input = allow_input || response.context_menu_opened();
    response.context_menu(|ui| {
        ui.set_min_width(210.0);
        if ui
            .add(Button::new(t("menu.copy_screen")).shortcut_text("Ctrl+Shift+C"))
            .clicked()
        {
            context_action = Some(PaneAction::Copy);
            ui.close();
        }
        if ui
            .add_enabled(
                menu_input,
                Button::new(t("menu.paste")).shortcut_text("Ctrl+V"),
            )
            .clicked()
        {
            context_action = Some(PaneAction::Paste);
            ui.close();
        }
        if ui.button(t("menu.select_all")).clicked() {
            context_action = Some(PaneAction::SelectAll(rows, cols));
            ui.close();
        }
        ui.separator();
        if ui
            .add(Button::new(t("menu.new_tab")).shortcut_text("Ctrl+Shift+T"))
            .clicked()
        {
            context_action = Some(PaneAction::NewTab);
            ui.close();
        }
        if ui
            .add(Button::new(t("menu.split_right")).shortcut_text("Ctrl+Shift+D"))
            .clicked()
        {
            context_action = Some(PaneAction::Split(SplitDirection::Row));
            ui.close();
        }
        if ui
            .add(Button::new(t("menu.split_down")).shortcut_text("Ctrl+Shift+B"))
            .clicked()
        {
            context_action = Some(PaneAction::Split(SplitDirection::Column));
            ui.close();
        }
        ui.separator();
        if ui
            .add(Button::new(t("menu.close_pane")).shortcut_text("Ctrl+Shift+W"))
            .clicked()
        {
            context_action = Some(PaneAction::ClosePane(pane_id));
            ui.close();
        }
        if ui
            .add(Button::new(t("menu.preferences")).shortcut_text("Ctrl+,"))
            .clicked()
        {
            context_action = Some(PaneAction::Preferences);
            ui.close();
        }
        if ui
            .add(Button::new(t("menu.statistics")).shortcut_text("Ctrl+Shift+S"))
            .clicked()
        {
            context_action = Some(PaneAction::Statistics);
            ui.close();
        }
    });

    PaneOutcome {
        clicked,
        selection_finished,
        middle_clicked,
        context_opened,
        context_action,
    }
}

fn cell_at(
    position: Pos2,
    inner: Rect,
    cell_w: f32,
    row_h: f32,
    rows: u16,
    cols: u16,
) -> Option<(u16, u16)> {
    if !inner.contains(position) || cell_w <= 0.0 || row_h <= 0.0 {
        return None;
    }
    Some(cell_at_clamped(position, inner, cell_w, row_h, rows, cols))
}

fn cell_at_clamped(
    position: Pos2,
    inner: Rect,
    cell_w: f32,
    row_h: f32,
    rows: u16,
    cols: u16,
) -> (u16, u16) {
    let col = ((position.x - inner.left()) / cell_w)
        .floor()
        .clamp(0.0, cols.saturating_sub(1) as f32) as u16;
    let row = ((position.y - inner.top()) / row_h)
        .floor()
        .clamp(0.0, rows.saturating_sub(1) as f32) as u16;
    (row, col)
}

fn tab_drop_index(tabs: &[(TabId, Rect)], dragged: TabId, pointer_x: f32) -> usize {
    tabs.iter()
        .filter(|(tab, _)| *tab != dragged)
        .filter(|(_, rect)| pointer_x > rect.center().x)
        .count()
}

fn tab_insert_x(tabs: &[(TabId, Rect)], dragged: TabId, index: usize) -> Option<f32> {
    let others: Vec<&Rect> = tabs
        .iter()
        .filter(|(tab, _)| *tab != dragged)
        .map(|(_, rect)| rect)
        .collect();
    if others.is_empty() {
        return None;
    }
    if index == 0 {
        Some(others[0].left() - 3.0)
    } else if index >= others.len() {
        Some(others[others.len() - 1].right() + 3.0)
    } else {
        Some((others[index - 1].right() + others[index].left()) * 0.5)
    }
}

fn reorder_tabs<T>(tabs: &mut Vec<T>, from: usize, to: usize) {
    if from == to || from >= tabs.len() {
        return;
    }
    let item = tabs.remove(from);
    let to = to.min(tabs.len());
    tabs.insert(to, item);
}

fn handle_terminal_events(
    ui: &egui::Ui,
    terminal: &mut Terminal,
    modes: Modes,
    dismiss_on_input: bool,
) {
    let events = ui.ctx().input(|input| input.events.clone());
    let modifiers = ui.ctx().input(|input| input.modifiers);
    let has_input = events.iter().any(|event| match event {
        Event::Text(_) | Event::Paste(_) | Event::PasteImage(_) => true,
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => matches!(key, Key::Enter) || (modifiers.ctrl && matches!(key, Key::C)),
        _ => false,
    });
    if has_input && dismiss_on_input {
        terminal.dismiss_attention();
    }

    for event in events {
        match event {
            Event::Key {
                key,
                pressed: true,
                modifiers: event_modifiers,
                ..
            } => {
                if terminal.finished()
                    && key == Key::Enter
                    && !event_modifiers.ctrl
                    && !event_modifiers.alt
                {
                    if let Err(error) = terminal.restart() {
                        eprintln!("roostly: no se pudo reiniciar la shell: {error:#}");
                    }
                    continue;
                }

                if event_modifiers.shift && matches!(key, Key::PageUp | Key::PageDown) {
                    terminal.scroll_page(key == Key::PageUp);
                    continue;
                }

                if event_modifiers.shift && key == Key::Home {
                    terminal.scroll_to_top();
                    continue;
                }
                if event_modifiers.shift && key == Key::End {
                    terminal.scroll_to_bottom();
                    continue;
                }

                // Ctrl+V lo convierte egui-winit en Event::Paste.
                if event_modifiers.ctrl && key == Key::V {
                    continue;
                }

                if let Some(bytes) = input::encode_key(key, event_modifiers, modes) {
                    terminal.write(bytes);
                }
            }
            Event::Text(text) => {
                if let Some(bytes) = input::encode_text(&text, modifiers) {
                    terminal.write(bytes);
                }
            }
            Event::Paste(text) => {
                terminal.write(input::encode_paste(&text, modes.bracketed_paste));
            }
            Event::PasteImage(image) => match terminal.save_paste_image(&image) {
                Ok(path) => {
                    let text = format!("{} ", path.display());
                    terminal.write(input::encode_paste(&text, modes.bracketed_paste));
                }
                Err(error) => {
                    eprintln!("roostly: no se pudo guardar la imagen pegada: {error:#}");
                    terminal.write(vec![0x16]);
                }
            },
            // egui-winit convierte Ctrl+C / Ctrl+X en estos eventos; una
            // terminal debe enviar el byte de control al proceso.
            Event::Copy => terminal.write(vec![0x03]),
            Event::Cut => terminal.write(vec![0x18]),
            _ => {}
        }
    }
}

fn draw_empty_state(ui: &mut egui::Ui, title: &str, subtitle: &str) -> bool {
    let rect = ui.available_rect_before_wrap();
    ui.painter()
        .rect_filled(rect, CornerRadius::ZERO, theme::BG);

    let mut create = false;
    ui.vertical_centered(|ui| {
        ui.add_space((rect.height() * 0.35).max(40.0));
        ui.heading(title);
        ui.add_space(6.0);
        ui.colored_label(theme::DIMMED, subtitle);
        ui.add_space(10.0);
        if ui.button(t("menu.new_tab")).clicked() {
            create = true;
        }
    });
    create
}

#[cfg(test)]
mod tests {
    use super::{Pos2, Rect, TabId, Vec2, reorder_tabs, tab_drop_index};

    fn tab_rect(x: f32) -> Rect {
        Rect::from_min_size(Pos2::new(x, 0.0), Vec2::new(90.0, 20.0))
    }

    #[test]
    fn tab_drop_index_skips_dragged_tab() {
        let first = TabId::from_u128(1);
        let second = TabId::from_u128(2);
        let third = TabId::from_u128(3);
        let tabs = [
            (first, tab_rect(0.0)),
            (second, tab_rect(100.0)),
            (third, tab_rect(200.0)),
        ];
        assert_eq!(tab_drop_index(&tabs, second, 5.0), 0);
        assert_eq!(tab_drop_index(&tabs, second, 150.0), 1);
        assert_eq!(tab_drop_index(&tabs, second, 400.0), 2);
    }

    #[test]
    fn reorder_tabs_moves_in_both_directions() {
        let mut tabs = vec!['a', 'b', 'c', 'd'];
        reorder_tabs(&mut tabs, 0, 2);
        assert_eq!(tabs, vec!['b', 'c', 'a', 'd']);
        reorder_tabs(&mut tabs, 3, 0);
        assert_eq!(tabs, vec!['d', 'b', 'c', 'a']);
        reorder_tabs(&mut tabs, 1, 1);
        assert_eq!(tabs, vec!['d', 'b', 'c', 'a']);
    }
}
