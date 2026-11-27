//! `termd` — daemon de sesiones persistentes.

fn main() {
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("termd {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--help" | "-h" => {
                println!("termd {} — daemon de roostly", env!("CARGO_PKG_VERSION"));
                println!("uso: termd [--foreground]");
                println!("  --foreground  logs a stderr (siempre en primer plano)");
                println!("  --version     muestra la versión");
                return;
            }
            "--foreground" | "-f" | "--termd" => {}
            other => {
                eprintln!("termd: argumento desconocido: {other}");
                std::process::exit(2);
            }
        }
    }

    if let Err(error) = termd::run_daemon(true) {
        eprintln!("termd: {error:#}");
        std::process::exit(1);
    }
}
