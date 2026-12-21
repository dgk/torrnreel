pub mod components;
pub mod files_view;
pub mod i18n;
pub mod library_view;
pub mod player_view;
pub mod theme;

use crate::app::TorrNReelApp;
use crate::model::{AppSettings, FontSource, Language};
use eframe::egui;
use std::path::PathBuf;

/// Formats a millisecond timestamp as `HH:MM:SS`.
pub fn format_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// Formats a millisecond timestamp as `HH:MM:SS.mmm`.
pub fn format_ms_precise(ms: u64) -> String {
    let millis = ms % 1000;
    format!("{}.{millis:03}", format_ms(ms))
}

/// Formats a byte count using binary units (`B`, `KB`, `MB`, `GB`, `TB`).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit_idx = 0usize;
    while value >= 1024.0 && unit_idx + 1 < UNITS.len() {
        value /= 1024.0;
        unit_idx += 1;
    }
    format!("{value:.2} {}", UNITS[unit_idx])
}

/// Editable draft representation of [`AppSettings`] for the Settings modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDraft {
    pub cache_dir_override: String,
    pub export_dir_override: String,
    pub initial_chunk_before_secs: u64,
    pub initial_chunk_after_secs: u64,
    pub expand_delta_secs: u64,
    pub show_subtitles_in_player: bool,
    pub language: Language,
    pub font_source: FontSource,
    pub cue_padding_ms: u64,
}

impl From<&AppSettings> for SettingsDraft {
    fn from(settings: &AppSettings) -> Self {
        Self {
            cache_dir_override: settings
                .cache_dir_override
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            export_dir_override: settings
                .export_dir_override
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            initial_chunk_before_secs: (settings.initial_chunk_before_ms / 1000).max(1),
            initial_chunk_after_secs: (settings.initial_chunk_after_ms / 1000).max(1),
            expand_delta_secs: (settings.expand_delta_ms / 1000).max(1),
            show_subtitles_in_player: settings.show_subtitles_in_player,
            language: settings.language,
            font_source: settings.font_source,
            cue_padding_ms: settings.cue_padding_ms.min(2000),
        }
    }
}

impl SettingsDraft {
    /// Converts the draft back into persisted [`AppSettings`].
    pub fn to_app_settings(&self) -> AppSettings {
        let parse_dir = |raw: &str| -> Option<PathBuf> {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        };
        AppSettings {
            cache_dir_override: parse_dir(&self.cache_dir_override),
            export_dir_override: parse_dir(&self.export_dir_override),
            initial_chunk_before_ms: self.initial_chunk_before_secs.max(1).saturating_mul(1000),
            initial_chunk_after_ms: self.initial_chunk_after_secs.max(1).saturating_mul(1000),
            expand_delta_ms: self.expand_delta_secs.max(1).saturating_mul(1000),
            show_subtitles_in_player: self.show_subtitles_in_player,
            language: self.language,
            font_source: self.font_source,
            cue_padding_ms: self.cue_padding_ms.min(2000),
        }
    }
}

fn section_header(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .strong()
            .color(theme::TEXT_PRIMARY),
    );
    ui.add_space(6.0);
}

fn folder_override_row(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    browse_label: &str,
    clear_label: &str,
) {
    ui.label(label);
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(value)
                .desired_width(240.0)
                .hint_text(hint),
        );
        if components::ghost_button(ui, true, browse_label).clicked()
            && let Some(dir) = rfd::FileDialog::new().pick_folder()
        {
            *value = dir.to_string_lossy().into_owned();
        }
        if components::ghost_button(ui, !value.is_empty(), clear_label).clicked() {
            value.clear();
        }
    });
    ui.end_row();
}

fn language_label(tr: &i18n::Strings, lang: Language) -> &'static str {
    match lang {
        Language::En => tr.settings_language_en,
        Language::Ru => tr.settings_language_ru,
    }
}

fn font_source_label(tr: &i18n::Strings, font: FontSource) -> &'static str {
    match font {
        FontSource::Bundled => tr.settings_font_bundled,
        FontSource::System => tr.settings_font_system,
        FontSource::OpenDyslexic => tr.settings_font_opendyslexic,
    }
}

/// Renders the global Settings modal window when `app.settings_open` is `true`.
pub fn show_settings_modal(ctx: &egui::Context, app: &mut TorrNReelApp) {
    if !app.settings_open {
        return;
    }

    let lang = app.settings.language;
    let tr = i18n::tr(lang);
    let mut is_open = app.settings_open;
    let mut should_save = false;
    let mut should_cancel = false;

    egui::Window::new(tr.settings_title)
        .id(egui::Id::unique("settings_modal"))
        .open(&mut is_open)
        .collapsible(false)
        .resizable(true)
        .default_width(580.0)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .max_height(660.0)
                .show(ui, |ui| {
                    // 1. Interface & Fonts
                    components::card_frame(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        section_header(ui, tr.settings_interface_section);
                        egui::Grid::new("settings_interface_grid")
                            .num_columns(2)
                            .spacing([12.0, 8.0])
                            .show(ui, |ui| {
                                ui.label(tr.settings_language);
                                egui::ComboBox::from_id_salt("settings_language_combo")
                                    .selected_text(language_label(tr, app.settings_draft.language))
                                    .show_ui(ui, |ui| {
                                        for option in [Language::En, Language::Ru] {
                                            ui.selectable_value(
                                                &mut app.settings_draft.language,
                                                option,
                                                language_label(tr, option),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label(tr.settings_font);
                                egui::ComboBox::from_id_salt("settings_font_combo")
                                    .selected_text(font_source_label(
                                        tr,
                                        app.settings_draft.font_source,
                                    ))
                                    .show_ui(ui, |ui| {
                                        for option in [
                                            FontSource::Bundled,
                                            FontSource::System,
                                            FontSource::OpenDyslexic,
                                        ] {
                                            ui.selectable_value(
                                                &mut app.settings_draft.font_source,
                                                option,
                                                font_source_label(tr, option),
                                            );
                                        }
                                    });
                                ui.end_row();
                            });
                    });

                    ui.add_space(8.0);

                    // 2. Storage Folders
                    components::card_frame(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        section_header(ui, tr.settings_storage_section);
                        egui::Grid::new("settings_storage_grid")
                            .num_columns(2)
                            .spacing([12.0, 8.0])
                            .show(ui, |ui| {
                                folder_override_row(
                                    ui,
                                    tr.settings_cache_dir_override,
                                    &mut app.settings_draft.cache_dir_override,
                                    tr.settings_cache_dir_hint,
                                    tr.browse,
                                    tr.clear,
                                );
                                folder_override_row(
                                    ui,
                                    tr.settings_export_dir_override,
                                    &mut app.settings_draft.export_dir_override,
                                    tr.settings_export_dir_hint,
                                    tr.browse,
                                    tr.clear,
                                );
                            });

                        ui.add_space(6.0);
                        let clips_path = app.store.clips_dir().display().to_string();
                        let cache_path = app.store.torrents_root().display().to_string();
                        ui.label(
                            egui::RichText::new(i18n::current_clips_folder(lang, &clips_path))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new(i18n::current_cache_folder(lang, &cache_path))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new(tr.settings_restart_note)
                                .small()
                                .color(theme::WARNING),
                        );
                    });

                    ui.add_space(8.0);

                    // 3. Chunk & Cue Windows
                    components::card_frame(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        section_header(ui, tr.settings_chunks_section);
                        egui::Grid::new("settings_chunk_grid")
                            .num_columns(2)
                            .spacing([12.0, 8.0])
                            .show(ui, |ui| {
                                ui.label(tr.settings_chunk_before);
                                ui.add(
                                    egui::DragValue::new(
                                        &mut app.settings_draft.initial_chunk_before_secs,
                                    )
                                    .range(1..=3600)
                                    .suffix(" s"),
                                );
                                ui.end_row();

                                ui.label(tr.settings_chunk_after);
                                ui.add(
                                    egui::DragValue::new(
                                        &mut app.settings_draft.initial_chunk_after_secs,
                                    )
                                    .range(1..=3600)
                                    .suffix(" s"),
                                );
                                ui.end_row();

                                ui.label(tr.settings_expand_delta);
                                ui.add(
                                    egui::DragValue::new(&mut app.settings_draft.expand_delta_secs)
                                        .range(1..=3600)
                                        .suffix(" s"),
                                );
                                ui.end_row();

                                ui.label(tr.settings_cue_padding);
                                ui.add(
                                    egui::DragValue::new(&mut app.settings_draft.cue_padding_ms)
                                        .range(0..=2000)
                                        .suffix(" ms"),
                                );
                                ui.end_row();
                            });
                    });

                    ui.add_space(8.0);

                    // 4. Player Subtitles
                    components::card_frame(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        section_header(ui, tr.settings_subtitles_section);
                        ui.checkbox(
                            &mut app.settings_draft.show_subtitles_in_player,
                            tr.settings_show_subtitles_in_player,
                        );
                    });
                });

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if components::primary_button(ui, true, tr.save).clicked() {
                    should_save = true;
                }
                if components::ghost_button(ui, true, tr.cancel).clicked() {
                    should_cancel = true;
                }
            });
        });

    if should_save {
        app.save_settings_from_draft();
        app.settings_open = false;
    } else if should_cancel || !is_open {
        app.settings_open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::{SettingsDraft, format_bytes, format_ms, format_ms_precise};
    use crate::model::AppSettings;
    use std::path::PathBuf;

    #[test]
    fn format_ms_and_precise_format_hh_mm_ss() {
        assert_eq!(format_ms(0), "00:00:00");
        assert_eq!(format_ms(3_723_450), "01:02:03");
        assert_eq!(format_ms_precise(3_723_450), "01:02:03.450");
        assert_eq!(format_ms_precise(5_009), "00:00:05.009");
    }

    #[test]
    fn format_bytes_formats_binary_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.00 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.00 MB");
    }

    #[test]
    fn settings_draft_roundtrips_app_settings() {
        assert!(!AppSettings::default().show_subtitles_in_player);
        let original = AppSettings {
            cache_dir_override: Some(PathBuf::from("D:/cache")),
            export_dir_override: None,
            initial_chunk_before_ms: 12_000,
            initial_chunk_after_ms: 45_000,
            expand_delta_ms: 20_000,
            show_subtitles_in_player: true,
            language: crate::model::Language::Ru,
            font_source: crate::model::FontSource::OpenDyslexic,
            cue_padding_ms: 450,
        };
        let mut draft = SettingsDraft::from(&original);
        assert_eq!(draft.cache_dir_override, "D:/cache");
        assert_eq!(draft.export_dir_override, "");
        assert_eq!(draft.initial_chunk_before_secs, 12);
        assert_eq!(draft.initial_chunk_after_secs, 45);
        assert_eq!(draft.expand_delta_secs, 20);
        assert!(draft.show_subtitles_in_player);
        assert_eq!(draft.language, crate::model::Language::Ru);
        assert_eq!(draft.font_source, crate::model::FontSource::OpenDyslexic);
        assert_eq!(draft.cue_padding_ms, 450);

        draft.export_dir_override = "  D:/exports  ".to_string();
        let converted = draft.to_app_settings();
        assert_eq!(converted.cache_dir_override, Some(PathBuf::from("D:/cache")));
        assert_eq!(
            converted.export_dir_override,
            Some(PathBuf::from("D:/exports"))
        );
        assert_eq!(converted.initial_chunk_before_ms, 12_000);
        assert_eq!(converted.initial_chunk_after_ms, 45_000);
        assert_eq!(converted.expand_delta_ms, 20_000);
        assert!(converted.show_subtitles_in_player);
        assert_eq!(converted.language, crate::model::Language::Ru);
        assert_eq!(converted.font_source, crate::model::FontSource::OpenDyslexic);
        assert_eq!(converted.cue_padding_ms, 450);

        draft.cue_padding_ms = 5_000;
        assert_eq!(draft.to_app_settings().cue_padding_ms, 2_000);
    }
}
