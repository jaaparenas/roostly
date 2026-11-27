//! Rutas XDG con overrides para tests.

use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Directorios de estado y de runtime del proyecto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
}

impl Paths {
    /// Construye rutas explícitas (tests, herramientas).
    pub fn new(state_dir: impl Into<PathBuf>, runtime_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            runtime_dir: runtime_dir.into(),
        }
    }

    /// Resuelve las rutas desde el entorno.
    ///
    /// Orden: `ROOSTLY_STATE_DIR` / `ROOSTLY_RUNTIME_DIR`, luego XDG, luego
    /// fallbacks bajo el home y `/tmp`.
    pub fn from_env() -> Self {
        let state_dir = match env::var_os("ROOSTLY_STATE_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => base_state_dir().join("roostly"),
        };

        let runtime_dir = match env::var_os("ROOSTLY_RUNTIME_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => base_runtime_dir().join("roostly"),
        };

        Self {
            state_dir,
            runtime_dir,
        }
    }

    /// Crea los directorios con permisos restrictivos.
    pub fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(&self.state_dir)?;
        fs::create_dir_all(&self.runtime_dir)?;
        set_mode(&self.runtime_dir, 0o700)?;
        set_mode(&self.state_dir, 0o700)?;
        Ok(())
    }

    pub fn workspace_file(&self) -> PathBuf {
        self.state_dir.join("workspace.json")
    }

    pub fn workspace_backup(&self) -> PathBuf {
        self.state_dir.join("workspace.json.bak")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.state_dir.join("sessions")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.state_dir.join("logs")
    }

    pub fn usage_dir(&self) -> PathBuf {
        self.state_dir.join("usage")
    }

    pub fn pricing_file(&self) -> PathBuf {
        self.state_dir.join("pricing.json")
    }

    pub fn socket_path(&self) -> PathBuf {
        self.runtime_dir.join("termd.sock")
    }

    pub fn pid_file(&self) -> PathBuf {
        self.runtime_dir.join("termd.pid")
    }

    pub fn gui_lock_file(&self) -> PathBuf {
        self.runtime_dir.join("gui.lock")
    }
}

fn base_state_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/state")))
        .unwrap_or_else(|| PathBuf::from(".local/state"))
}

fn base_runtime_dir() -> PathBuf {
    dirs::runtime_dir().unwrap_or_else(|| {
        // No hay XDG_RUNTIME_DIR: directorio por UID para no compartir socket.
        PathBuf::from("/tmp").join(format!("roostly-{}", unsafe { libc::geteuid() }))
    })
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(mode);
    fs::set_permissions(path, perms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn ensure_creates_private_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::new(temp.path().join("state"), temp.path().join("run"));
        paths.ensure().unwrap();

        assert!(paths.state_dir.is_dir());
        assert!(paths.runtime_dir.is_dir());
        let mode = fs::metadata(&paths.runtime_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn derived_paths_live_inside_base_dirs() {
        let paths = Paths::new("/state", "/run");
        assert_eq!(
            paths.workspace_file(),
            PathBuf::from("/state/workspace.json")
        );
        assert_eq!(paths.socket_path(), PathBuf::from("/run/termd.sock"));
    }
}
