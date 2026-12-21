use crate::model::FontSource;
use eframe::egui::{self, Color32, CornerRadius, FontData, FontFamily, FontId, Margin, Stroke, TextStyle};
use std::sync::Arc;

/// NLE Graphite window / canvas background (`#111317`).
pub const BG_WINDOW: Color32 = Color32::from_rgb(0x11, 0x13, 0x17);
/// Elevated panels and modal surfaces (`#181B21`).
pub const BG_PANEL: Color32 = Color32::from_rgb(0x18, 0x1B, 0x21);
/// Card and list row surfaces (`#1D2129`).
pub const BG_CARD: Color32 = Color32::from_rgb(0x1D, 0x21, 0x29);
/// Hovered card / interactive row surface (`#232833`).
pub const BG_CARD_HOVER: Color32 = Color32::from_rgb(0x23, 0x28, 0x33);
/// Text inputs, timeline tracks, and deep recessed containers (`#0F1115`).
pub const BG_INPUT: Color32 = Color32::from_rgb(0x0F, 0x11, 0x15);
/// Video cinema viewport backdrop (`#0A0C0F`).
pub const BG_VIEWPORT: Color32 = Color32::from_rgb(0x0A, 0x0C, 0x0F);
/// Crisp 1px structural border (`#2A303B`).
pub const BORDER: Color32 = Color32::from_rgb(0x2A, 0x30, 0x3B);

/// Primary action / active highlight / active downloaded segment (`#0284C7`).
pub const ACCENT: Color32 = Color32::from_rgb(0x02, 0x84, 0xC7);
/// Bright sky accent for focus rings, active indicators, and links (`#38BDF8`).
pub const ACCENT_BRIGHT: Color32 = Color32::from_rgb(0x38, 0xBD, 0xF8);
/// Downloaded inactive segment bar (`#0E7490`).
pub const SEGMENT_TEAL: Color32 = Color32::from_rgb(0x0E, 0x74, 0x90);
/// Clips and In/Out trim marker accent (`#F59E0B`).
pub const CLIP_AMBER: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);
/// Shaded translucent amber fill for trim spans and clip badges.
pub const CLIP_AMBER_DIM: Color32 = Color32::from_rgba_premultiplied(46, 30, 2, 48);

/// Success / exported / full 100% status (`#4ADE80`).
pub const SUCCESS: Color32 = Color32::from_rgb(0x4A, 0xDE, 0x80);
/// Warning / outdated MP4 status (`#FACC15`).
pub const WARNING: Color32 = Color32::from_rgb(0xFA, 0xCC, 0x15);
/// Danger / destructive action / error status (`#F87171`).
pub const DANGER: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);

/// Primary readable foreground text (`#F1F5F9`).
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xF1, 0xF5, 0xF9);
/// Muted secondary labels and metadata (`#8B95A5`).
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x8B, 0x95, 0xA5);

const INTER_BYTES: &[u8] = include_bytes!("../../assets/fonts/Inter-Variable.ttf");
const JB_MONO_BYTES: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf");
const OPENDYSLEXIC_BYTES: &[u8] = include_bytes!("../../assets/fonts/OpenDyslexic-Regular.otf");

const FONT_INTER: &str = "inter";
const FONT_JB_MONO: &str = "jetbrains_mono";
const FONT_OPENDYSLEXIC: &str = "opendyslexic";
const FONT_SYSTEM_UI: &str = "system_ui";
const FONT_SYSTEM_MONO: &str = "system_mono";

#[cfg(target_os = "windows")]
const SYSTEM_UI_CANDIDATES: &[&str] = &[r"C:\Windows\Fonts\segoeui.ttf"];
#[cfg(target_os = "macos")]
const SYSTEM_UI_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/SFNS.ttf",
    "/System/Library/Fonts/Supplemental/Arial.ttf",
];
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const SYSTEM_UI_CANDIDATES: &[&str] = &[];

#[cfg(target_os = "windows")]
const SYSTEM_MONO_CANDIDATES: &[&str] = &[r"C:\Windows\Fonts\consola.ttf"];
#[cfg(target_os = "macos")]
const SYSTEM_MONO_CANDIDATES: &[&str] = &["/System/Library/Fonts/Menlo.ttc"];
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const SYSTEM_MONO_CANDIDATES: &[&str] = &[];

fn load_first_available_font(candidates: &[&str]) -> Option<Vec<u8>> {
    for path in candidates {
        match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => return Some(bytes),
            Ok(_) => {
                tracing::warn!(font_path = path, "System font file was empty; trying next candidate");
            }
            Err(_) => {}
        }
    }
    None
}

fn prepend_fonts(defs: &mut egui::FontDefinitions, family: FontFamily, names: &[&str]) {
    let list = defs.families.entry(family).or_default();
    for name in names.iter().rev() {
        let key = (*name).to_string();
        if !list.iter().any(|existing| existing == &key) {
            list.insert(0, key);
        } else {
            list.retain(|existing| existing != &key);
            list.insert(0, key);
        }
    }
}

fn prepend_system_or_fallback(
    defs: &mut egui::FontDefinitions,
    family: FontFamily,
    candidates: &[&str],
    system_key: &str,
    fallback_key: &str,
    kind_label: &str,
) {
    if let Some(bytes) = load_first_available_font(candidates) {
        defs.font_data
            .insert(system_key.to_string(), Arc::new(FontData::from_owned(bytes)));
        prepend_fonts(defs, family, &[system_key, fallback_key]);
    } else {
        tracing::warn!(
            candidates = ?candidates,
            "No readable system {kind_label} font found; falling back to bundled {fallback_key}"
        );
        prepend_fonts(defs, family, &[fallback_key]);
    }
}

/// Builds `egui::FontDefinitions` for the selected [`FontSource`], always keeping bundled
/// `Inter` (Latin + Cyrillic) and `JetBrains Mono` in the fallback chains.
pub fn build_fonts(font_source: FontSource) -> egui::FontDefinitions {
    let mut defs = egui::FontDefinitions::default();

    defs.font_data.insert(
        FONT_INTER.to_string(),
        Arc::new(FontData::from_static(INTER_BYTES)),
    );
    defs.font_data.insert(
        FONT_JB_MONO.to_string(),
        Arc::new(FontData::from_static(JB_MONO_BYTES)),
    );

    match font_source {
        FontSource::Bundled => {
            prepend_fonts(&mut defs, FontFamily::Proportional, &[FONT_INTER]);
            prepend_fonts(&mut defs, FontFamily::Monospace, &[FONT_JB_MONO]);
        }
        FontSource::OpenDyslexic => {
            defs.font_data.insert(
                FONT_OPENDYSLEXIC.to_string(),
                Arc::new(FontData::from_static(OPENDYSLEXIC_BYTES)),
            );
            // Keep Inter immediately after OpenDyslexic so Cyrillic glyphs always render cleanly.
            prepend_fonts(
                &mut defs,
                FontFamily::Proportional,
                &[FONT_OPENDYSLEXIC, FONT_INTER],
            );
            prepend_fonts(&mut defs, FontFamily::Monospace, &[FONT_JB_MONO]);
        }
        FontSource::System => {
            prepend_system_or_fallback(
                &mut defs,
                FontFamily::Proportional,
                SYSTEM_UI_CANDIDATES,
                FONT_SYSTEM_UI,
                FONT_INTER,
                "proportional",
            );
            prepend_system_or_fallback(
                &mut defs,
                FontFamily::Monospace,
                SYSTEM_MONO_CANDIDATES,
                FONT_SYSTEM_MONO,
                FONT_JB_MONO,
                "monospace",
            );
        }
    }

    defs
}

/// Applies font definitions for `font_source` to the running `egui::Context` immediately.
pub fn apply_fonts(ctx: &egui::Context, font_source: FontSource) {
    ctx.set_fonts(build_fonts(font_source));
}

/// Applies the global NLE Graphite dark theme, typography scale, spacing, and fonts.
pub fn apply(ctx: &egui::Context, font_source: FontSource) {
    apply_fonts(ctx, font_source);
    ctx.set_theme(egui::Theme::Dark);

    ctx.all_styles_mut(|style| {
        let mut visuals = egui::Visuals::dark();

        let radius_6 = CornerRadius::same(6);

        visuals.dark_mode = true;
        visuals.override_text_color = Some(TEXT_PRIMARY);
        visuals.weak_text_color = Some(TEXT_MUTED);
        visuals.window_fill = BG_PANEL;
        visuals.panel_fill = BG_WINDOW;
        visuals.extreme_bg_color = BG_INPUT;
        visuals.text_edit_bg_color = Some(BG_INPUT);
        visuals.faint_bg_color = BG_CARD;
        visuals.window_stroke = Stroke::new(1.0, BORDER);
        visuals.window_corner_radius = radius_6;
        visuals.menu_corner_radius = radius_6;

        visuals.widgets.noninteractive.bg_fill = BG_CARD;
        visuals.widgets.noninteractive.weak_bg_fill = BG_PANEL;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.noninteractive.corner_radius = radius_6;

        visuals.widgets.inactive.bg_fill = BG_CARD;
        visuals.widgets.inactive.weak_bg_fill = BG_CARD;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.inactive.corner_radius = radius_6;

        visuals.widgets.hovered.bg_fill = BG_CARD_HOVER;
        visuals.widgets.hovered.weak_bg_fill = BG_CARD_HOVER;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_BRIGHT);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.hovered.corner_radius = radius_6;

        visuals.widgets.active.bg_fill = ACCENT;
        visuals.widgets.active.weak_bg_fill = ACCENT;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT_BRIGHT);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        visuals.widgets.active.corner_radius = radius_6;

        visuals.widgets.open.bg_fill = BG_CARD_HOVER;
        visuals.widgets.open.weak_bg_fill = BG_CARD_HOVER;
        visuals.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.open.corner_radius = radius_6;

        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(0x02, 0x84, 0xC7, 110);
        visuals.selection.stroke = Stroke::new(1.0, ACCENT_BRIGHT);

        visuals.hyperlink_color = ACCENT_BRIGHT;
        visuals.warn_fg_color = WARNING;
        visuals.error_fg_color = DANGER;
        visuals.text_cursor.stroke = Stroke::new(2.0, ACCENT_BRIGHT);
        visuals.slider_trailing_fill = true;

        style.visuals = visuals;
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.window_margin = Margin::same(14);
        style.spacing.indent = 16.0;

        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(18.0, FontFamily::Proportional),
        );
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::{apply, build_fonts};
    use crate::model::FontSource;
    use eframe::egui;

    #[test]
    fn build_fonts_populates_proportional_and_monospace_for_all_sources() {
        for source in [FontSource::Bundled, FontSource::System, FontSource::OpenDyslexic] {
            let defs = build_fonts(source);
            let prop = defs.families.get(&egui::FontFamily::Proportional).unwrap();
            let mono = defs.families.get(&egui::FontFamily::Monospace).unwrap();
            assert!(!prop.is_empty(), "Proportional empty for {source:?}");
            assert!(!mono.is_empty(), "Monospace empty for {source:?}");
            for font_name in prop.iter().chain(mono.iter()) {
                assert!(
                    defs.font_data.contains_key(font_name),
                    "missing font_data {font_name}"
                );
            }
            match source {
                FontSource::Bundled => {
                    assert_eq!(prop[0], "inter");
                    assert_eq!(mono[0], "jetbrains_mono");
                }
                FontSource::OpenDyslexic => {
                    assert_eq!(prop[0], "opendyslexic");
                    assert_eq!(prop[1], "inter");
                    assert_eq!(mono[0], "jetbrains_mono");
                }
                FontSource::System => {
                    assert!(prop.iter().any(|name| name == "inter"));
                    assert!(mono.iter().any(|name| name == "jetbrains_mono"));
                }
            }
        }
    }

    #[test]
    fn egui_context_parses_and_lays_out_latin_cyrillic_and_mono_for_all_sources() {
        for source in [FontSource::Bundled, FontSource::System, FontSource::OpenDyslexic] {
            let ctx = egui::Context::default();
            apply(&ctx, source);
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let prop_galley = ui.painter().layout_no_wrap(
                    "TorrNReel Клип".to_string(),
                    egui::FontId::proportional(14.0),
                    super::TEXT_PRIMARY,
                );
                assert!(prop_galley.rect.width() > 0.0);
                let mono_galley = ui.painter().layout_no_wrap(
                    "00:01:23.450".to_string(),
                    egui::FontId::monospace(13.0),
                    super::TEXT_PRIMARY,
                );
                assert!(mono_galley.rect.width() > 0.0);
            });
            out.textures_delta.clear();
        }
    }
}
