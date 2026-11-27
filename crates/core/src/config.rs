//! Constantes de la v1. Sin configuración externa todavía.

/// Líneas de scrollback por sesión.
pub const SCROLLBACK_LINES: usize = 5_000;
/// Tope del journal de reconstrucción (base + eventos).
pub const JOURNAL_CAP_BYTES: usize = 1024 * 1024;
/// Intervalo de snapshot a disco.
pub const SNAPSHOT_INTERVAL_SECS: u64 = 10;
/// Debounce de escritura del workspace.
pub const STATE_DEBOUNCE_MS: u64 = 300;
/// Zona de arrastre de un divisor.
pub const DIVIDER_HIT_PX: f32 = 6.0;
/// Grosor visible de un divisor.
pub const DIVIDER_VISIBLE_PX: f32 = 1.0;
/// Mínimo de columnas de un panel.
pub const MIN_PANE_COLS: u16 = 20;
/// Mínimo de filas de un panel.
pub const MIN_PANE_ROWS: u16 = 4;
/// Gracia antes de matar una sesión huérfana.
pub const ORPHAN_GRACE_SECS: u64 = 60;
/// Tamaño de fuente por defecto.
pub const DEFAULT_FONT_SIZE: f32 = 14.0;
/// Nombre de la aplicación para rutas y ficheros.
pub const APP_NAME: &str = "roostly";
/// Nombre visible de la aplicación.
pub const APP_DISPLAY_NAME: &str = "Roostly";
