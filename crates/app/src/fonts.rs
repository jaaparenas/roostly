//! Tipografías de la interfaz: Inter para la UI y una mono moderna para la terminal.
//!
//! Se cargan desde el sistema para no inflar el binario. Si no están disponibles,
//! se conservan las fuentes por defecto de egui sin romper nada.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily, FontId};

pub const UI_REGULAR: &str = "Inter";
pub const UI_MEDIUM: &str = "Inter Medium";
pub const UI_SEMIBOLD: &str = "Inter SemiBold";
pub const MONO: &str = "Terminal Mono";

const UI_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
    "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
    "/usr/share/fonts/truetype/inter/Inter[opsz,wght].ttf",
    "/usr/local/share/fonts/Inter-Regular.ttf",
];

const UI_MEDIUM_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/opentype/inter/Inter-Medium.otf",
    "/usr/share/fonts/truetype/inter/Inter-Medium.ttf",
];

const UI_SEMIBOLD_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/opentype/inter/Inter-SemiBold.otf",
    "/usr/share/fonts/truetype/inter/Inter-SemiBold.ttf",
];

const MONO_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
    "/usr/share/fonts/truetype/jetbrains/JetBrainsMono-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
    "/usr/share/fonts/truetype/ubuntu/UbuntuSansMono[wght].ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
];

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let proportional_fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    let regular_path = env_font("ROOSTLY_UI_FONT").or_else(|| find(UI_CANDIDATES));
    let medium_path = env_font("ROOSTLY_UI_MEDIUM_FONT")
        .or_else(|| find(UI_MEDIUM_CANDIDATES))
        .or_else(|| regular_path.clone());
    let semibold_path = env_font("ROOSTLY_UI_SEMIBOLD_FONT")
        .or_else(|| find(UI_SEMIBOLD_CANDIDATES))
        .or_else(|| regular_path.clone());
    let mono_path = env_font("ROOSTLY_MONO_FONT").or_else(|| find(MONO_CANDIDATES));

    let regular = insert_font(&mut fonts, UI_REGULAR, regular_path.as_deref());
    let medium = insert_font(&mut fonts, UI_MEDIUM, medium_path.as_deref());
    let semibold = insert_font(&mut fonts, UI_SEMIBOLD, semibold_path.as_deref());
    let mono = insert_font(&mut fonts, MONO, mono_path.as_deref());

    if regular {
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, UI_REGULAR.to_owned());
    }

    named_family(
        &mut fonts,
        UI_REGULAR,
        regular.then_some(UI_REGULAR),
        &proportional_fallback,
    );
    named_family(
        &mut fonts,
        UI_MEDIUM,
        (medium || regular).then_some(UI_MEDIUM),
        &proportional_fallback,
    );
    named_family(
        &mut fonts,
        UI_SEMIBOLD,
        (semibold || regular).then_some(UI_SEMIBOLD),
        &proportional_fallback,
    );

    if mono {
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, MONO.to_owned());
    }

    ctx.set_fonts(fonts);
}

fn named_family(
    fonts: &mut FontDefinitions,
    name: &str,
    primary: Option<&str>,
    fallback: &[String],
) {
    let mut chain = Vec::with_capacity(fallback.len() + 1);
    if let Some(primary) = primary {
        chain.push(primary.to_owned());
    }
    chain.extend(fallback.iter().cloned());
    if chain.is_empty() {
        return;
    }
    fonts.families.insert(FontFamily::Name(name.into()), chain);
}

fn insert_font(fonts: &mut FontDefinitions, name: &str, path: Option<&Path>) -> bool {
    let Some(path) = path else {
        return false;
    };
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    fonts
        .font_data
        .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
    true
}

fn env_font(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| path.is_file())
}

pub fn find(candidates: &[&str]) -> Option<PathBuf> {
    for candidate in candidates {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    let home = std::env::var_os("HOME")?;
    let base = PathBuf::from(home);
    for dir in [base.join(".local/share/fonts"), base.join(".fonts")] {
        for candidate in candidates {
            if let Some(name) = Path::new(candidate).file_name() {
                let path = dir.join(name);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    None
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(UI_REGULAR.into()))
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(UI_MEDIUM.into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(UI_SEMIBOLD.into()))
}
