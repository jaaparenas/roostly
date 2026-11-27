//! Modelo de workspace, árbol de splits y operaciones puras sobre el layout.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

use crate::config::DEFAULT_FONT_SIZE;

pub type TabId = Uuid;
pub type PaneId = Uuid;
pub type SplitId = Uuid;
pub type SessionId = Uuid;

pub const SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub schema_version: u32,
    pub active_tab: Option<TabId>,
    #[serde(default)]
    pub window: WindowState,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub tabs: Vec<Tab>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            active_tab: None,
            window: WindowState::default(),
            settings: Settings::default(),
            tabs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub locale: LocalePreference,
    #[serde(default = "default_true")]
    pub attention_heuristics: bool,
    #[serde(default = "default_true")]
    pub dismiss_attention_on_input: bool,
    #[serde(default = "default_true")]
    pub show_token_usage: bool,
    #[serde(default = "default_retention")]
    pub usage_retention_months: u32,
    #[serde(default)]
    pub notifications: NotificationSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            locale: LocalePreference::System,
            attention_heuristics: true,
            dismiss_attention_on_input: true,
            show_token_usage: true,
            usage_retention_months: default_retention(),
            notifications: NotificationSettings::default(),
        }
    }
}

impl Settings {
    pub fn repair(&mut self) {
        self.usage_retention_months = self.usage_retention_months.clamp(1, 120);
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalePreference {
    #[default]
    System,
    En,
    Es,
}

impl LocalePreference {
    /// Resuelve el locale activo: `System` mira `LC_ALL`/`LANG`.
    pub fn resolve(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Es => "es",
            Self::System => {
                let value = std::env::var("LC_ALL")
                    .or_else(|_| std::env::var("LANG"))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if value.starts_with("es") { "es" } else { "en" }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationSettings {
    #[serde(default)]
    pub desktop: bool,
    #[serde(default)]
    pub sound: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    #[serde(default = "default_width")]
    pub width: f32,
    #[serde(default = "default_height")]
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: default_width(),
            height: default_height(),
            maximized: false,
            font_size: default_font_size(),
        }
    }
}

impl WindowState {
    pub fn clamp(&mut self) {
        if !self.width.is_finite() {
            self.width = default_width();
        }
        if !self.height.is_finite() {
            self.height = default_height();
        }
        if !self.font_size.is_finite() {
            self.font_size = default_font_size();
        }
        self.width = self.width.clamp(400.0, 8192.0);
        self.height = self.height.clamp(300.0, 8192.0);
        self.font_size = self.font_size.clamp(8.0, 48.0);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub name: String,
    pub focused_pane: Option<PaneId>,
    pub layout: LayoutNode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LayoutNode {
    Pane {
        id: PaneId,
        session: Option<SessionId>,
        #[serde(default)]
        restore: Option<RestoreInfo>,
    },
    Split {
        id: SplitId,
        direction: SplitDirection,
        ratio: f32,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RestoreInfo {
    pub shell: String,
    pub cwd: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDirection {
    /// Hijos lado a lado; el divisor es vertical.
    Row,
    /// Hijos apilados; el divisor es horizontal.
    Column,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error("pestaña no encontrada")]
    TabNotFound,
    #[error("panel no encontrado")]
    PaneNotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseOutcome {
    /// `true` si al cerrar el panel se cerró la pestaña por ser el último.
    pub tab_closed: bool,
    pub focused: Option<PaneId>,
}

impl Workspace {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_tab(&mut self, name: impl Into<String>) -> TabId {
        let tab = Tab::new(name);
        let id = tab.id;
        self.tabs.push(tab);
        self.active_tab = Some(id);
        id
    }

    pub fn insert_tab(&mut self, tab: Tab, activate: bool) {
        let id = tab.id;
        self.tabs.push(tab);
        if activate {
            self.active_tab = Some(id);
        }
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.active_tab.and_then(|id| self.tab(id))
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active_tab?;
        self.tab_mut(id)
    }

    pub fn set_active_tab(&mut self, id: TabId) -> bool {
        if self.tab(id).is_some() {
            self.active_tab = Some(id);
            true
        } else {
            false
        }
    }

    pub fn rename_tab(&mut self, id: TabId, name: impl AsRef<str>) -> bool {
        let name = name.as_ref().trim();
        if name.is_empty() {
            return false;
        }
        match self.tab_mut(id) {
            Some(tab) => {
                tab.name = name.to_owned();
                true
            }
            None => false,
        }
    }

    pub fn close_tab(&mut self, id: TabId) -> bool {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return false;
        };
        let removed = self.tabs.remove(index);
        self.fix_active_after_removal(index, removed.id);
        true
    }

    pub fn split_pane(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        direction: SplitDirection,
        session: Option<SessionId>,
    ) -> Result<PaneId, LayoutError> {
        let tab = self.tab_mut(tab_id).ok_or(LayoutError::TabNotFound)?;
        tab.split_pane(pane_id, direction, session)
    }

    /// Cierra un panel. Si era el último de la pestaña, cierra la pestaña.
    pub fn close_pane(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
    ) -> Result<CloseOutcome, LayoutError> {
        let index = self
            .tabs
            .iter()
            .position(|tab| tab.id == tab_id)
            .ok_or(LayoutError::TabNotFound)?;

        if self.tabs[index].layout.pane_id() == Some(pane_id) {
            let removed = self.tabs.remove(index);
            self.fix_active_after_removal(index, removed.id);
            return Ok(CloseOutcome {
                tab_closed: true,
                focused: None,
            });
        }

        let tab = &mut self.tabs[index];
        match remove_node(&mut tab.layout, pane_id) {
            RemoveOutcome::NotFound => Err(LayoutError::PaneNotFound),
            RemoveOutcome::Removed => {
                // Defensivo: la raíz siempre se maneja arriba.
                let removed = self.tabs.remove(index);
                self.fix_active_after_removal(index, removed.id);
                Ok(CloseOutcome {
                    tab_closed: true,
                    focused: None,
                })
            }
            RemoveOutcome::Replaced(new_root) => {
                tab.layout = new_root;
                tab.repair_focus();
                Ok(CloseOutcome {
                    tab_closed: false,
                    focused: tab.focused_pane,
                })
            }
            RemoveOutcome::Handled => {
                tab.repair_focus();
                Ok(CloseOutcome {
                    tab_closed: false,
                    focused: tab.focused_pane,
                })
            }
        }
    }

    pub fn set_session(&mut self, tab_id: TabId, pane_id: PaneId, session: SessionId) -> bool {
        self.tab_mut(tab_id)
            .is_some_and(|tab| tab.layout.set_session(pane_id, Some(session)))
    }

    pub fn set_restore(&mut self, tab_id: TabId, pane_id: PaneId, restore: RestoreInfo) -> bool {
        self.tab_mut(tab_id)
            .is_some_and(|tab| tab.layout.set_restore(pane_id, Some(restore)))
    }

    /// Sanea datos cargados de disco: ratios, foco, pestaña activa, ventana.
    pub fn repair(&mut self) {
        self.window.clamp();
        self.settings.repair();
        for tab in &mut self.tabs {
            if tab.name.trim().is_empty() {
                tab.name = "Terminal".to_owned();
            }
            tab.layout.repair();
            tab.repair_focus();
        }
        if self
            .active_tab
            .is_none_or(|id| !self.tabs.iter().any(|tab| tab.id == id))
        {
            self.active_tab = self.tabs.first().map(|tab| tab.id);
        }
    }

    fn fix_active_after_removal(&mut self, removed_index: usize, removed_id: TabId) {
        if self.active_tab != Some(removed_id) {
            return;
        }
        let next = if self.tabs.is_empty() {
            None
        } else {
            Some(self.tabs[removed_index.min(self.tabs.len() - 1)].id)
        };
        self.active_tab = next;
    }
}

impl Tab {
    /// Crea una pestaña con un panel sin sesión asignada.
    pub fn new(name: impl Into<String>) -> Self {
        let pane = Uuid::new_v4();
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            focused_pane: Some(pane),
            layout: LayoutNode::Pane {
                id: pane,
                session: None,
                restore: None,
            },
        }
    }

    pub fn split_pane(
        &mut self,
        target: PaneId,
        direction: SplitDirection,
        session: Option<SessionId>,
    ) -> Result<PaneId, LayoutError> {
        let new_pane = Uuid::new_v4();
        let new_node = LayoutNode::Pane {
            id: new_pane,
            session,
            restore: None,
        };
        if !split_in(&mut self.layout, target, direction, new_node) {
            return Err(LayoutError::PaneNotFound);
        }
        self.focused_pane = Some(new_pane);
        Ok(new_pane)
    }

    pub fn pane_ids(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        self.layout.collect_panes(&mut out);
        out
    }

    pub fn repair_focus(&mut self) {
        let panes = self.pane_ids();
        if self.focused_pane.is_none_or(|pane| !panes.contains(&pane)) {
            self.focused_pane = panes.first().copied();
        }
    }
}

impl LayoutNode {
    pub fn pane_id(&self) -> Option<PaneId> {
        match self {
            Self::Pane { id, .. } => Some(*id),
            Self::Split { .. } => None,
        }
    }

    pub fn session_id(&self) -> Option<SessionId> {
        match self {
            Self::Pane { session, .. } => *session,
            Self::Split { .. } => None,
        }
    }

    pub fn find_pane(&self, id: PaneId) -> Option<&LayoutNode> {
        match self {
            Self::Pane { id: current, .. } if *current == id => Some(self),
            Self::Pane { .. } => None,
            Self::Split { first, second, .. } => {
                first.find_pane(id).or_else(|| second.find_pane(id))
            }
        }
    }

    pub fn set_session(&mut self, pane: PaneId, value: Option<SessionId>) -> bool {
        match self {
            Self::Pane { id, session, .. } if *id == pane => {
                *session = value;
                true
            }
            Self::Pane { .. } => false,
            Self::Split { first, second, .. } => {
                first.set_session(pane, value) || second.set_session(pane, value)
            }
        }
    }

    pub fn set_restore(&mut self, pane: PaneId, value: Option<RestoreInfo>) -> bool {
        match self {
            Self::Pane { id, restore, .. } if *id == pane => {
                *restore = value;
                true
            }
            Self::Pane { .. } => false,
            Self::Split { first, second, .. } => {
                first.set_restore(pane, value.clone()) || second.set_restore(pane, value)
            }
        }
    }

    pub fn set_ratio(&mut self, split: SplitId, ratio: f32) -> bool {
        match self {
            Self::Pane { .. } => false,
            Self::Split {
                id,
                ratio: current,
                first,
                second,
                ..
            } => {
                if *id == split {
                    *current = if ratio.is_finite() {
                        ratio.clamp(0.1, 0.9)
                    } else {
                        0.5
                    };
                    true
                } else {
                    first.set_ratio(split, ratio) || second.set_ratio(split, ratio)
                }
            }
        }
    }

    pub fn repair(&mut self) {
        match self {
            Self::Pane { .. } => {}
            Self::Split {
                ratio,
                first,
                second,
                ..
            } => {
                *ratio = if ratio.is_finite() {
                    ratio.clamp(0.1, 0.9)
                } else {
                    0.5
                };
                first.repair();
                second.repair();
            }
        }
    }

    fn collect_panes(&self, out: &mut Vec<PaneId>) {
        match self {
            Self::Pane { id, .. } => out.push(*id),
            Self::Split { first, second, .. } => {
                first.collect_panes(out);
                second.collect_panes(out);
            }
        }
    }

    fn placeholder() -> Self {
        Self::Pane {
            id: Uuid::nil(),
            session: None,
            restore: None,
        }
    }
}

fn split_in(
    node: &mut LayoutNode,
    target: PaneId,
    direction: SplitDirection,
    new_node: LayoutNode,
) -> bool {
    if node.pane_id() == Some(target) {
        let old = std::mem::replace(node, LayoutNode::placeholder());
        *node = LayoutNode::Split {
            id: Uuid::new_v4(),
            direction,
            ratio: 0.5,
            first: Box::new(old),
            second: Box::new(new_node),
        };
        return true;
    }

    let owned = std::mem::replace(node, LayoutNode::placeholder());
    let (id, current_direction, ratio, mut first, mut second) = match owned {
        LayoutNode::Split {
            id,
            direction,
            ratio,
            first,
            second,
        } => (id, direction, ratio, first, second),
        other => {
            *node = other;
            return false;
        }
    };

    let found = if contains_pane(&first, target) {
        split_in(&mut first, target, direction, new_node)
    } else if contains_pane(&second, target) {
        split_in(&mut second, target, direction, new_node)
    } else {
        false
    };

    *node = LayoutNode::Split {
        id,
        direction: current_direction,
        ratio,
        first,
        second,
    };
    found
}

fn contains_pane(node: &LayoutNode, target: PaneId) -> bool {
    match node {
        LayoutNode::Pane { id, .. } => *id == target,
        LayoutNode::Split { first, second, .. } => {
            contains_pane(first, target) || contains_pane(second, target)
        }
    }
}

enum RemoveOutcome {
    NotFound,
    /// El nodo era el objetivo y se dejó un placeholder; el padre lo sustituye.
    Removed,
    /// Este nodo queda sustituido por `LayoutNode`.
    Replaced(LayoutNode),
    /// Se encontró y se resolvió más abajo; este nodo sigue vivo.
    Handled,
}

fn remove_node(node: &mut LayoutNode, target: PaneId) -> RemoveOutcome {
    if node.pane_id() == Some(target) {
        *node = LayoutNode::placeholder();
        return RemoveOutcome::Removed;
    }

    let owned = std::mem::replace(node, LayoutNode::placeholder());
    let (id, direction, ratio, mut first, mut second) = match owned {
        LayoutNode::Split {
            id,
            direction,
            ratio,
            first,
            second,
        } => (id, direction, ratio, first, second),
        other => {
            *node = other;
            return RemoveOutcome::NotFound;
        }
    };

    let outcome = if first.pane_id() == Some(target) {
        RemoveOutcome::Replaced(std::mem::replace(
            second.as_mut(),
            LayoutNode::placeholder(),
        ))
    } else if second.pane_id() == Some(target) {
        RemoveOutcome::Replaced(std::mem::replace(first.as_mut(), LayoutNode::placeholder()))
    } else {
        match remove_node(&mut first, target) {
            RemoveOutcome::NotFound => match remove_node(&mut second, target) {
                RemoveOutcome::NotFound => RemoveOutcome::NotFound,
                RemoveOutcome::Removed => RemoveOutcome::Replaced(std::mem::replace(
                    first.as_mut(),
                    LayoutNode::placeholder(),
                )),
                RemoveOutcome::Replaced(new) => {
                    *second = new;
                    RemoveOutcome::Handled
                }
                RemoveOutcome::Handled => RemoveOutcome::Handled,
            },
            RemoveOutcome::Removed => RemoveOutcome::Replaced(std::mem::replace(
                second.as_mut(),
                LayoutNode::placeholder(),
            )),
            RemoveOutcome::Replaced(new) => {
                *first = new;
                RemoveOutcome::Handled
            }
            RemoveOutcome::Handled => RemoveOutcome::Handled,
        }
    };

    match outcome {
        RemoveOutcome::NotFound => {
            *node = LayoutNode::Split {
                id,
                direction,
                ratio,
                first,
                second,
            };
            RemoveOutcome::NotFound
        }
        RemoveOutcome::Handled => {
            *node = LayoutNode::Split {
                id,
                direction,
                ratio,
                first,
                second,
            };
            RemoveOutcome::Handled
        }
        RemoveOutcome::Replaced(new) => RemoveOutcome::Replaced(new),
        RemoveOutcome::Removed => unreachable!("la raíz se maneja antes"),
    }
}

fn default_true() -> bool {
    true
}

fn default_retention() -> u32 {
    12
}

fn default_width() -> f32 {
    1100.0
}

fn default_height() -> f32 {
    720.0
}

fn default_font_size() -> f32 {
    DEFAULT_FONT_SIZE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane_ids(tab: &Tab) -> Vec<PaneId> {
        tab.pane_ids()
    }

    #[test]
    fn split_root_creates_two_panes_and_focuses_new() {
        let mut ws = Workspace::new();
        let tab_id = ws.add_tab("api");
        let root = pane_ids(ws.tab(tab_id).unwrap())[0];
        let new = ws
            .split_pane(tab_id, root, SplitDirection::Row, None)
            .unwrap();

        let tab = ws.tab(tab_id).unwrap();
        assert_eq!(pane_ids(tab).len(), 2);
        assert_eq!(tab.focused_pane, Some(new));
        assert!(matches!(
            tab.layout,
            LayoutNode::Split { ratio, .. } if ratio == 0.5
        ));
    }

    #[test]
    fn split_unknown_pane_fails() {
        let mut ws = Workspace::new();
        let tab_id = ws.add_tab("api");
        let err = ws
            .split_pane(tab_id, Uuid::new_v4(), SplitDirection::Row, None)
            .unwrap_err();
        assert_eq!(err, LayoutError::PaneNotFound);
    }

    #[test]
    fn closing_nested_pane_promotes_sibling() {
        let mut ws = Workspace::new();
        let tab_id = ws.add_tab("api");
        let root = pane_ids(ws.tab(tab_id).unwrap())[0];
        let right = ws
            .split_pane(tab_id, root, SplitDirection::Row, None)
            .unwrap();
        let bottom = ws
            .split_pane(tab_id, right, SplitDirection::Column, None)
            .unwrap();

        let outcome = ws.close_pane(tab_id, bottom).unwrap();
        assert!(!outcome.tab_closed);
        assert_eq!(pane_ids(ws.tab(tab_id).unwrap()), vec![root, right]);
        assert_eq!(ws.tab(tab_id).unwrap().focused_pane, Some(root));
    }

    #[test]
    fn closing_last_pane_closes_tab() {
        let mut ws = Workspace::new();
        let tab_id = ws.add_tab("api");
        let pane = pane_ids(ws.tab(tab_id).unwrap())[0];

        let outcome = ws.close_pane(tab_id, pane).unwrap();
        assert!(outcome.tab_closed);
        assert!(ws.tabs.is_empty());
        assert_eq!(ws.active_tab, None);
    }

    #[test]
    fn closing_pane_keeps_focus_valid() {
        let mut ws = Workspace::new();
        let tab_id = ws.add_tab("api");
        let root = pane_ids(ws.tab(tab_id).unwrap())[0];
        let focus = ws
            .split_pane(tab_id, root, SplitDirection::Row, None)
            .unwrap();

        ws.close_pane(tab_id, focus).unwrap();
        assert_eq!(ws.tab(tab_id).unwrap().focused_pane, Some(root));
    }

    #[test]
    fn ratio_is_clamped() {
        let mut node = LayoutNode::Split {
            id: Uuid::new_v4(),
            direction: SplitDirection::Row,
            ratio: 0.5,
            first: Box::new(LayoutNode::Pane {
                id: Uuid::new_v4(),
                session: None,
                restore: None,
            }),
            second: Box::new(LayoutNode::Pane {
                id: Uuid::new_v4(),
                session: None,
                restore: None,
            }),
        };
        let split = match &node {
            LayoutNode::Split { id, .. } => *id,
            _ => unreachable!(),
        };
        assert!(node.set_ratio(split, 5.0));
        assert!(matches!(node, LayoutNode::Split { ratio, .. } if ratio == 0.9));
        assert!(node.set_ratio(split, f32::NAN));
        assert!(matches!(node, LayoutNode::Split { ratio, .. } if ratio == 0.5));
    }

    #[test]
    fn workspace_json_roundtrip() {
        let mut ws = Workspace::new();
        let tab_id = ws.add_tab("api");
        let pane = pane_ids(ws.tab(tab_id).unwrap())[0];
        ws.set_restore(
            tab_id,
            pane,
            RestoreInfo {
                shell: "/bin/bash".into(),
                cwd: "/tmp".into(),
            },
        );
        ws.split_pane(tab_id, pane, SplitDirection::Column, None)
            .unwrap();

        let json = serde_json::to_string_pretty(&ws).unwrap();
        let back: Workspace = serde_json::from_str(&json).unwrap();
        assert_eq!(ws, back);
    }

    #[test]
    fn repair_fixes_invalid_state() {
        let pane = Uuid::new_v4();
        let mut ws = Workspace {
            schema_version: SCHEMA_VERSION,
            active_tab: Some(Uuid::new_v4()),
            window: WindowState {
                width: f32::NAN,
                height: 10.0,
                maximized: false,
                font_size: 900.0,
            },
            settings: Settings::default(),
            tabs: vec![Tab {
                id: Uuid::new_v4(),
                name: "  ".into(),
                focused_pane: Some(Uuid::new_v4()),
                layout: LayoutNode::Split {
                    id: Uuid::new_v4(),
                    direction: SplitDirection::Row,
                    ratio: 7.5,
                    first: Box::new(LayoutNode::Pane {
                        id: pane,
                        session: None,
                        restore: None,
                    }),
                    second: Box::new(LayoutNode::Pane {
                        id: Uuid::new_v4(),
                        session: None,
                        restore: None,
                    }),
                },
            }],
        };
        ws.repair();

        assert_eq!(ws.active_tab, Some(ws.tabs[0].id));
        assert_eq!(ws.tabs[0].name, "Terminal");
        assert_eq!(ws.tabs[0].focused_pane, Some(pane));
        assert_eq!(ws.window.width, 1100.0);
        assert_eq!(ws.window.font_size, 48.0);
        assert!(matches!(
            ws.tabs[0].layout,
            LayoutNode::Split { ratio, .. } if ratio == 0.9
        ));
    }
}
