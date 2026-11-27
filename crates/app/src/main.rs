use fs2::FileExt;
use roostly_core::Paths;

rust_i18n::i18n!("locales", fallback = "en");

mod app;
mod fonts;
mod i18n;
mod input;
#[cfg(test)]
mod journal;
mod terminal;
mod theme;
mod usage;

use roostly_core::config::{APP_DISPLAY_NAME, APP_NAME};

fn main() -> eframe::Result {
    if std::env::args().skip(1).any(|arg| arg == "--termd") {
        if let Err(error) = termd::run_daemon(false) {
            eprintln!("roostly daemon: {error:#}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let paths = Paths::from_env();
    let _ = paths.ensure();
    let gui_lock = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.gui_lock_file())
    {
        Ok(file) => file,
        Err(error) => {
            eprintln!("roostly: no se pudo abrir el lock de instancia: {error}");
            return Ok(());
        }
    };
    if gui_lock.try_lock_exclusive().is_err() {
        eprintln!("roostly: ya hay otra instancia abierta");
        return Ok(());
    }

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(APP_DISPLAY_NAME)
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([400.0, 300.0]),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(app::RoostlyApp::new(cc)))),
    )
}
