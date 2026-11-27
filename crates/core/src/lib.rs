//! Núcleo independiente de UI: modelo de workspace, layout, geometría y persistencia.

pub mod config;
pub mod geometry;
pub mod paths;
pub mod store;
pub mod workspace;

pub use config::*;
pub use geometry::{DividerRect, LayoutGeometry, Metrics, PaneRect, Rect, compute_layout};
pub use paths::Paths;
pub use store::{Store, StoreError};
pub use workspace::{
    CloseOutcome, LayoutError, LayoutNode, LocalePreference, NotificationSettings, PaneId,
    RestoreInfo, SCHEMA_VERSION, SessionId, Settings, SplitDirection, SplitId, Tab, TabId,
    WindowState, Workspace,
};
