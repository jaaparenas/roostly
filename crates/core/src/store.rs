//! Persistencia del workspace en JSON: escritura atómica, `.bak` y cuarentena.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::workspace::{SCHEMA_VERSION, Workspace};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("error de E/S en {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("JSON corrupto en {path}: {source}")]
    Corrupt {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("no se pudo serializar el workspace: {source}")]
    Serialize {
        #[source]
        source: serde_json::Error,
    },
    #[error("versión de esquema {found} no soportada (máxima {supported})")]
    UnsupportedVersion { found: u32, supported: u32 },
}

#[derive(Debug, Clone)]
pub struct Store {
    state_dir: PathBuf,
}

impl Store {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
        }
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn workspace_path(&self) -> PathBuf {
        self.state_dir.join("workspace.json")
    }

    pub fn backup_path(&self) -> PathBuf {
        self.state_dir.join("workspace.json.bak")
    }

    /// Carga el workspace. Si el principal está corrupto intenta el `.bak`.
    ///
    /// Un principal corrupto se mueve a `workspace.corrupt.<ms>.json`. Si no
    /// hay copia válida se devuelve `None` (workspace nuevo).
    pub fn load(&self) -> Result<Option<Workspace>, StoreError> {
        let primary = self.workspace_path();
        let backup = self.backup_path();

        match self.read_path(&primary) {
            Ok(Some(ws)) => return self.finish(ws).map(Some),
            Ok(None) => {}
            Err(StoreError::Corrupt { .. }) => {
                let _ = self.quarantine(&primary);
            }
            Err(error) => return Err(error),
        }

        match self.read_path(&backup) {
            Ok(Some(ws)) => self.finish(ws).map(Some),
            Ok(None) => Ok(None),
            Err(StoreError::Corrupt { .. }) => {
                let _ = self.quarantine(&backup);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Guarda el workspace de forma atómica y mantiene una copia `.bak`.
    pub fn save(&self, workspace: &Workspace) -> Result<(), StoreError> {
        fs::create_dir_all(&self.state_dir).map_err(|source| StoreError::Io {
            path: self.state_dir.clone(),
            source,
        })?;

        let mut snapshot = workspace.clone();
        snapshot.schema_version = SCHEMA_VERSION;
        let bytes = serde_json::to_vec_pretty(&snapshot)
            .map_err(|source| StoreError::Serialize { source })?;

        let primary = self.workspace_path();
        let backup = self.backup_path();
        let tmp = self.state_dir.join(".workspace.json.tmp");

        fs::write(&tmp, &bytes).map_err(|source| StoreError::Io {
            path: tmp.clone(),
            source,
        })?;

        let sync_result = File::open(&tmp)
            .and_then(|file| file.sync_all())
            .map_err(|source| StoreError::Io {
                path: tmp.clone(),
                source,
            });
        if let Err(error) = sync_result {
            let _ = fs::remove_file(&tmp);
            return Err(error);
        }

        if primary.exists() {
            let _ = fs::remove_file(&backup);
            fs::rename(&primary, &backup).map_err(|source| StoreError::Io {
                path: backup.clone(),
                source,
            })?;
        }

        fs::rename(&tmp, &primary).map_err(|source| StoreError::Io {
            path: primary.clone(),
            source,
        })?;

        if let Ok(dir) = File::open(&self.state_dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    fn read_path(&self, path: &Path) -> Result<Option<Workspace>, StoreError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(StoreError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };

        let workspace = serde_json::from_slice(&bytes).map_err(|source| StoreError::Corrupt {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(Some(workspace))
    }

    fn finish(&self, mut workspace: Workspace) -> Result<Workspace, StoreError> {
        if workspace.schema_version > SCHEMA_VERSION {
            return Err(StoreError::UnsupportedVersion {
                found: workspace.schema_version,
                supported: SCHEMA_VERSION,
            });
        }
        // Punto de migración: por ahora solo existe la v1.
        workspace.schema_version = SCHEMA_VERSION;
        workspace.repair();
        Ok(workspace)
    }

    fn quarantine(&self, path: &Path) -> io::Result<PathBuf> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let target = self
            .state_dir
            .join(format!("workspace.corrupt.{stamp}.json"));
        fs::rename(path, &target)?;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{SplitDirection, WindowState};

    fn sample(name: &str) -> Workspace {
        let mut ws = Workspace::new();
        ws.window = WindowState::default();
        ws.add_tab(name);
        ws
    }

    #[test]
    fn save_and_load_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path());
        let ws = sample("api");

        store.save(&ws).unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(ws, loaded);
        assert!(!temp.path().join(".workspace.json.tmp").exists());
    }

    #[test]
    fn missing_state_is_none() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path());
        assert!(store.load().unwrap().is_none());
    }

    #[test]
    fn corrupt_primary_falls_back_to_backup() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path());
        let first = sample("first");
        store.save(&first).unwrap();
        store.save(&sample("second")).unwrap();

        fs::write(store.workspace_path(), b"{ not json").unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.tabs[0].name, "first");
        assert!(
            fs::read_dir(temp.path())
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("workspace.corrupt."))
        );
    }

    #[test]
    fn corrupt_without_backup_returns_none() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path());
        fs::write(store.workspace_path(), b"nope").unwrap();

        assert!(store.load().unwrap().is_none());
        assert!(!store.workspace_path().exists());
    }

    #[test]
    fn future_schema_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path());
        let mut ws = sample("api");
        ws.schema_version = 99;
        fs::write(store.workspace_path(), serde_json::to_vec(&ws).unwrap()).unwrap();

        assert!(matches!(
            store.load(),
            Err(StoreError::UnsupportedVersion {
                found: 99,
                supported: SCHEMA_VERSION
            })
        ));
    }

    #[test]
    fn load_repairs_invalid_ratios() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path());
        let mut ws = sample("api");
        let tab_id = ws.active_tab.unwrap();
        let pane = ws.tab(tab_id).unwrap().pane_ids()[0];
        ws.split_pane(tab_id, pane, SplitDirection::Row, None)
            .unwrap();

        let mut json: serde_json::Value = serde_json::to_value(&ws).unwrap();
        *json.pointer_mut("/tabs/0/layout/ratio").unwrap() = serde_json::json!(42.0);
        fs::write(store.workspace_path(), serde_json::to_vec(&json).unwrap()).unwrap();

        let loaded = store.load().unwrap().unwrap();
        assert!(matches!(
            loaded.tabs[0].layout,
            crate::workspace::LayoutNode::Split { ratio, .. } if ratio == 0.9
        ));
    }
}
