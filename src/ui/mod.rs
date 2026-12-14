pub mod files_view;
pub mod i18n;
pub mod library_view;
pub mod player_view;
pub mod theme;

use crate::app::TorrNReelApp;
use crate::model::AppSettings;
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
            ..AppSettings::default()
        }
    }
}

/// Renders the global Settings modal window when `app.settings_open` is `true`.
pub fn show_settings_modal(ctx: &egui::Context, app: &mut TorrNReelApp) {
    if !app.settings_open {
        return;
    }

    let mut is_open = app.settings_open;
    let mut should_save = false;
    let mut should_cancel = false;

    egui::Window::new("Settings")
        .open(&mut is_open)
        .collapsible(false)
        .resizable(true)
        .default_width(520.0)
        .show(ctx, |ui| {
            ui.label("Storage Folders");
            ui.add_space(4.0);

            egui::Grid::new("settings_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Cache directory override:");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut app.settings_draft.cache_dir_override)
                                .desired_width(240.0)
                                .hint_text("Default app data directory"),
                        );
                        if ui.button("Browse...").clicked()
                            && let Some(dir) = rfd::FileDialog::new().pick_folder()
                        {
                            app.settings_draft.cache_dir_override =
                                dir.to_string_lossy().into_owned();
                        }
                        if ui.button("Clear").clicked() {
                            app.settings_draft.cache_dir_override.clear();
                        }
                    });
                    ui.end_row();

                    ui.label("Export directory override:");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut app.settings_draft.export_dir_override)
                                .desired_width(240.0)
                                .hint_text("Default clips directory"),
                        );
                        if ui.button("Browse...").clicked()
                            && let Some(dir) = rfd::FileDialog::new().pick_folder()
                        {
                            app.settings_draft.export_dir_override =
                                dir.to_string_lossy().into_owned();
                        }
                        if ui.button("Clear").clicked() {
                            app.settings_draft.export_dir_override.clear();
                        }
                    });
                    ui.end_row();
                });

            ui.add_space(6.0);
            ui.small(format!("Current clips export folder: {}", app.store.clips_dir().display()));
            ui.small(format!(
                "Current torrent cache folder: {} (restart app to apply cache path changes)",
                app.store.torrents_root().display()
            ));

            ui.separator();
            ui.label("Chunk Download Windows");
            ui.add_space(4.0);

            egui::Grid::new("settings_chunk_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Initial chunk before target:");
                    ui.add(
                        egui::DragValue::new(&mut app.settings_draft.initial_chunk_before_secs)
                            .range(1..=3600)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.label("Initial chunk after target:");
                    ui.add(
                        egui::DragValue::new(&mut app.settings_draft.initial_chunk_after_secs)
                            .range(1..=3600)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.label("Expand segment delta:");
                    ui.add(
                        egui::DragValue::new(&mut app.settings_draft.expand_delta_secs)
                            .range(1..=3600)
                            .suffix(" s"),
                    );
                    ui.end_row();
                });

            ui.add_space(6.0);
            ui.separator();
            ui.label("Player Subtitles");
            ui.add_space(4.0);
            ui.checkbox(
                &mut app.settings_draft.show_subtitles_in_player,
                "Show subtitles overlay in player",
            );

            ui.add_space(10.0);
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    should_save = true;
                }
                if ui.button("Cancel").clicked() {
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
            ..AppSettings::default()
        };
        let mut draft = SettingsDraft::from(&original);
        assert_eq!(draft.cache_dir_override, "D:/cache");
        assert_eq!(draft.export_dir_override, "");
        assert_eq!(draft.initial_chunk_before_secs, 12);
        assert_eq!(draft.initial_chunk_after_secs, 45);
        assert_eq!(draft.expand_delta_secs, 20);
        assert!(draft.show_subtitles_in_player);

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
    }
}
