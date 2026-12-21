use crate::app::{Screen, TorrNReelApp};
use crate::model::{TorrentEntry, TorrentSource};
use crate::ui::{
    self,
    components::{
        BadgeTone, ConfirmAction, ConfirmActionStyle, ConfirmModalOutcome, app_header_bar, badge,
        card_frame, confirm_modal, danger_button, empty_state, ghost_button, primary_button,
        search_input,
    },
    i18n::{self, Strings},
    theme,
};
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Sort order options for the torrent library list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibrarySort {
    #[default]
    Recent,
    Name,
    CacheSize,
    Clips,
}

/// Ephemeral UI state owned by Level 1 `LibraryView`.
#[derive(Debug, Default)]
pub struct LibraryUiState {
    pub search_query: String,
    pub sort_by: LibrarySort,
    pub pending_remove_hash: Option<String>,
}

/// Filters `entries` by `query` (case-insensitive substring on name or info hash) and sorts
/// according to `sort_by`.
pub fn filter_and_sort_library(
    entries: &[TorrentEntry],
    cache_bytes_by_hash: &HashMap<String, u64>,
    query: &str,
    sort_by: LibrarySort,
) -> Vec<TorrentEntry> {
    let needle = query.trim().to_lowercase();
    let mut filtered: Vec<TorrentEntry> = entries
        .iter()
        .filter(|entry| {
            needle.is_empty()
                || entry.name.to_lowercase().contains(&needle)
                || entry.info_hash.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect();

    filtered.sort_by(|a, b| match sort_by {
        LibrarySort::Recent => b
            .last_opened_at
            .cmp(&a.last_opened_at)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.info_hash.cmp(&b.info_hash)),
        LibrarySort::Name => a
            .name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| b.last_opened_at.cmp(&a.last_opened_at))
            .then_with(|| a.info_hash.cmp(&b.info_hash)),
        LibrarySort::CacheSize => {
            let a_bytes = cache_bytes_by_hash.get(&a.info_hash).copied().unwrap_or(0);
            let b_bytes = cache_bytes_by_hash.get(&b.info_hash).copied().unwrap_or(0);
            b_bytes
                .cmp(&a_bytes)
                .then_with(|| b.last_opened_at.cmp(&a.last_opened_at))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        }
        LibrarySort::Clips => b
            .clip_count
            .cmp(&a.clip_count)
            .then_with(|| b.last_opened_at.cmp(&a.last_opened_at))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
    });

    filtered
}

fn sort_label(tr: &Strings, sort: LibrarySort) -> &'static str {
    match sort {
        LibrarySort::Recent => tr.sort_recent,
        LibrarySort::Name => tr.sort_name,
        LibrarySort::CacheSize => tr.sort_cache_size,
        LibrarySort::Clips => tr.sort_clips,
    }
}

fn is_torrent_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"))
}

fn first_dropped_torrent(dropped: &[egui::DroppedFileHandle]) -> Option<PathBuf> {
    dropped.iter().find_map(|file| {
        let path = file.path();
        is_torrent_file(path).then(|| path.to_path_buf())
    })
}

fn entry_tooltip(entry: &TorrentEntry, tr: &Strings) -> String {
    let source_line = match &entry.source {
        TorrentSource::Magnet { uri } => format!("{} {uri}", tr.tooltip_magnet_prefix),
        TorrentSource::TorrentFile { original_path, .. } => {
            format!("{} {}", tr.tooltip_file_prefix, original_path.display())
        }
    };
    format!(
        "{}\n{} {}\n{source_line}",
        entry.name, tr.tooltip_info_hash_prefix, entry.info_hash
    )
}

fn handle_torrent_drop(ui: &egui::Ui, app: &mut TorrNReelApp, tr: &Strings) {
    let can_accept_drop = app.screen == Screen::Library
        && !app.settings_open
        && app.library_ui.pending_remove_hash.is_none()
        && app.opening_torrent.is_none();

    if !can_accept_drop {
        return;
    }

    let (has_hovered, dropped_files) = ui.ctx().input(|i| {
        (
            !i.raw.hovered_files.is_empty(),
            i.raw.dropped_files.clone(),
        )
    });

    if has_hovered {
        let rect = ui.max_rect();
        let painter = ui.painter_at(rect);
        painter.rect(
            rect.shrink(4.0),
            egui::CornerRadius::same(8),
            egui::Color32::from_rgba_unmultiplied(0x02, 0x84, 0xC7, 36),
            egui::Stroke::new(2.0, theme::ACCENT_BRIGHT),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            tr.drop_torrent_hint,
            egui::FontId::proportional(16.0),
            theme::TEXT_PRIMARY,
        );
    }

    if !dropped_files.is_empty() {
        if let Some(path) = first_dropped_torrent(&dropped_files) {
            app.open_torrent_file(path);
        } else {
            app.banner_error = Some(tr.drop_torrent_invalid_error.to_string());
        }
    }
}

/// Renders Level 1: Torrent Library view.
pub fn show(ui: &mut egui::Ui, app: &mut TorrNReelApp) {
    let lang = app.settings.language;
    let tr = i18n::tr(lang);

    let header = app_header_bar(ui, tr.app_name, None, tr.settings_button, |_| {});
    if header.settings_clicked {
        app.open_settings_modal();
    }

    ui.add_space(10.0);

    let is_busy = app.opening_torrent.is_some();

    card_frame(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let can_open_magnet = !is_busy && !app.magnet_input.trim().is_empty();

        let (enter_trigger, (open_clicked, browse_clicked)) = egui::Sides::new()
            .shrink_left()
            .height(28.0)
            .show(
                ui,
                |ui| {
                    let prev_wrap = ui.style().wrap_mode;
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    ui.label(egui::RichText::new(tr.magnet_uri_label).color(theme::TEXT_MUTED));
                    ui.style_mut().wrap_mode = prev_wrap;

                    let input_width = ui.available_width().max(120.0);
                    let edit_resp = ui.add_enabled(
                        !is_busy,
                        egui::TextEdit::singleline(&mut app.magnet_input)
                            .desired_width(input_width)
                            .hint_text(tr.magnet_uri_hint),
                    );
                    let enter_pressed =
                        edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    enter_pressed && can_open_magnet
                },
                |ui| {
                    let prev_wrap = ui.style().wrap_mode;
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    let browse = ghost_button(ui, !is_busy, tr.browse_torrent_button).clicked();
                    let open = primary_button(ui, can_open_magnet, tr.open_add_button).clicked();
                    ui.style_mut().wrap_mode = prev_wrap;
                    (open, browse)
                },
            );

        if open_clicked || enter_trigger {
            let uri = app.magnet_input.trim().to_string();
            app.open_magnet_uri(uri);
        }
        if browse_clicked
            && let Some(path) = rfd::FileDialog::new()
                .add_filter(tr.torrent_files_filter, &["torrent"])
                .pick_file()
        {
            app.open_torrent_file(path);
        }

        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(tr.drop_torrent_hint)
                .small()
                .color(theme::TEXT_MUTED),
        );

        if let Some(status) = &app.opening_torrent {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(egui::RichText::new(status).color(theme::ACCENT_BRIGHT));
            });
        }
    });

    ui.add_space(12.0);

    if app.library.is_empty() {
        empty_state(ui, tr.library_empty_title, tr.library_empty_body, None);
    } else {
        ui.horizontal(|ui| {
            search_input(
                ui,
                &mut app.library_ui.search_query,
                tr.library_search_hint,
                tr.clear,
                260.0,
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::ComboBox::from_id_salt("library_sort_combo")
                    .selected_text(sort_label(tr, app.library_ui.sort_by))
                    .show_ui(ui, |ui| {
                        for option in [
                            LibrarySort::Recent,
                            LibrarySort::Name,
                            LibrarySort::CacheSize,
                            LibrarySort::Clips,
                        ] {
                            ui.selectable_value(
                                &mut app.library_ui.sort_by,
                                option,
                                sort_label(tr, option),
                            );
                        }
                    });
                ui.label(egui::RichText::new(tr.library_sort_label).color(theme::TEXT_MUTED));
            });
        });

        ui.add_space(8.0);

        let filtered = filter_and_sort_library(
            &app.library,
            &app.cache_bytes_by_hash,
            &app.library_ui.search_query,
            app.library_ui.sort_by,
        );

        if filtered.is_empty() {
            if empty_state(
                ui,
                tr.library_no_match_title,
                tr.library_no_match_body,
                Some(tr.reset_filter),
            ) {
                app.library_ui.search_query.clear();
                app.library_ui.sort_by = LibrarySort::Recent;
            }
        } else {
            let mut open_hash: Option<String> = None;

            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for entry in &filtered {
                        let cache_bytes = app
                            .cache_bytes_by_hash
                            .get(&entry.info_hash)
                            .copied()
                            .unwrap_or(0);
                        let last_opened = entry
                            .last_opened_at
                            .with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M")
                            .to_string();

                        card_frame(ui).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let (title_clicked, open_clicked) = egui::Sides::new()
                                .shrink_left()
                                .truncate()
                                .height(28.0)
                                .show(
                                    ui,
                                    |ui| {
                                        let title_resp = ui
                                            .add(
                                                egui::Label::new(
                                                    egui::RichText::new(&entry.name)
                                                        .strong()
                                                        .size(15.0)
                                                        .color(theme::TEXT_PRIMARY),
                                                )
                                                .truncate()
                                                .sense(egui::Sense::click()),
                                            )
                                            .on_hover_text(entry_tooltip(entry, tr));
                                        if title_resp.hovered() && !is_busy {
                                            ui.ctx()
                                                .set_cursor_icon(egui::CursorIcon::PointingHand);
                                        }
                                        title_resp.clicked() && !is_busy
                                    },
                                    |ui| {
                                        if danger_button(ui, !is_busy, tr.remove_button).clicked() {
                                            app.library_ui.pending_remove_hash =
                                                Some(entry.info_hash.clone());
                                        }
                                        primary_button(ui, !is_busy, tr.open).clicked()
                                    },
                                );
                            if title_clicked || open_clicked {
                                open_hash = Some(entry.info_hash.clone());
                            }

                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                badge(
                                    ui,
                                    &i18n::videos_count(lang, entry.video_count),
                                    BadgeTone::Sky,
                                );
                                badge(
                                    ui,
                                    &i18n::cache_size_badge(lang, &ui::format_bytes(cache_bytes)),
                                    BadgeTone::Neutral,
                                );
                                badge(
                                    ui,
                                    &i18n::clips_count(lang, entry.clip_count),
                                    if entry.clip_count > 0 {
                                        BadgeTone::Amber
                                    } else {
                                        BadgeTone::Neutral
                                    },
                                );
                                badge(ui, &last_opened, BadgeTone::Neutral);
                            });
                        });
                        ui.add_space(6.0);
                    }
                });

            if let Some(hash) = open_hash
                && let Some(entry) = filtered.into_iter().find(|e| e.info_hash == hash)
            {
                app.open_library_entry(&entry);
            }
        }
    }

    if let Some(target_hash) = app.library_ui.pending_remove_hash.clone() {
        if let Some(entry) = app.library.iter().find(|e| e.info_hash == target_hash) {
            let cache_bytes = app
                .cache_bytes_by_hash
                .get(&entry.info_hash)
                .copied()
                .unwrap_or(0);
            let size_str = ui::format_bytes(cache_bytes);
            let body = i18n::remove_torrent_body(lang, &entry.name, &size_str);
            let delete_cache_label = i18n::remove_cache_button(lang, &size_str);
            let actions = [
                ConfirmAction {
                    label: tr.remove_keep_cache_button,
                    style: ConfirmActionStyle::Ghost,
                },
                ConfirmAction {
                    label: &delete_cache_label,
                    style: ConfirmActionStyle::Danger,
                },
            ];

            match confirm_modal(
                ui.ctx(),
                "library_remove_torrent_modal",
                tr.remove_modal_title,
                &body,
                tr.cancel,
                &actions,
            ) {
                ConfirmModalOutcome::Open => {}
                ConfirmModalOutcome::Cancelled => {
                    app.library_ui.pending_remove_hash = None;
                }
                ConfirmModalOutcome::Action(0) => {
                    app.library_ui.pending_remove_hash = None;
                    app.remove_library_entry(&target_hash, false);
                }
                ConfirmModalOutcome::Action(1) => {
                    app.library_ui.pending_remove_hash = None;
                    app.remove_library_entry(&target_hash, true);
                }
                ConfirmModalOutcome::Action(_) => {}
            }
        } else {
            app.library_ui.pending_remove_hash = None;
        }
    }

    handle_torrent_drop(ui, app, tr);
}

#[cfg(test)]
mod tests {
    use super::{LibrarySort, filter_and_sort_library, is_torrent_file};
    use crate::model::{TorrentEntry, TorrentSource};
    use chrono::{Duration, Utc};
    use std::collections::HashMap;
    use std::path::Path;

    #[test]
    fn library_filter_and_sort_orders_by_recent_name_cache_and_clips() {
        let now = Utc::now();
        let make = |hash: &str, name: &str, mins_ago: i64, clips: usize| TorrentEntry {
            info_hash: hash.to_string(),
            name: name.to_string(),
            source: TorrentSource::Magnet {
                uri: format!("magnet:?xt=urn:btih:{hash}"),
            },
            added_at: now - Duration::minutes(mins_ago),
            last_opened_at: now - Duration::minutes(mins_ago),
            video_count: 2,
            clip_count: clips,
        };
        let entries = vec![
            make("h1", "Zebra Movie", 30, 1),
            make("h2", "Alpha Series", 5, 4),
            make("h3", "Beta Clip Pack", 60, 2),
        ];
        let cache = HashMap::from([("h1".into(), 500), ("h2".into(), 100), ("h3".into(), 900)]);

        let recent = filter_and_sort_library(&entries, &cache, "", LibrarySort::Recent);
        assert_eq!(
            recent.iter().map(|e| e.info_hash.as_str()).collect::<Vec<_>>(),
            vec!["h2", "h1", "h3"]
        );

        let by_name = filter_and_sort_library(&entries, &cache, "", LibrarySort::Name);
        assert_eq!(
            by_name.iter().map(|e| e.info_hash.as_str()).collect::<Vec<_>>(),
            vec!["h2", "h3", "h1"]
        );

        let by_cache = filter_and_sort_library(&entries, &cache, "", LibrarySort::CacheSize);
        assert_eq!(
            by_cache.iter().map(|e| e.info_hash.as_str()).collect::<Vec<_>>(),
            vec!["h3", "h1", "h2"]
        );

        let by_clips = filter_and_sort_library(&entries, &cache, "", LibrarySort::Clips);
        assert_eq!(
            by_clips.iter().map(|e| e.info_hash.as_str()).collect::<Vec<_>>(),
            vec!["h2", "h3", "h1"]
        );

        let filtered = filter_and_sort_library(&entries, &cache, "alpha", LibrarySort::Recent);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].info_hash, "h2");
    }

    #[test]
    fn torrent_extension_check_is_case_insensitive() {
        assert!(is_torrent_file(Path::new("movie.torrent")));
        assert!(is_torrent_file(Path::new("C:/Downloads/SHOW.TORRENT")));
        assert!(!is_torrent_file(Path::new("movie.mkv")));
        assert!(!is_torrent_file(Path::new("no_extension")));
    }

    #[test]
    fn entry_tooltip_uses_localized_prefixes() {
        let entry = TorrentEntry {
            info_hash: "abcdef1234".to_string(),
            name: "Sample".to_string(),
            source: TorrentSource::Magnet {
                uri: "magnet:?xt=urn:btih:abcdef1234".to_string(),
            },
            added_at: Utc::now(),
            last_opened_at: Utc::now(),
            video_count: 1,
            clip_count: 0,
        };
        let ru = crate::ui::i18n::tr(crate::model::Language::Ru);
        let tip = super::entry_tooltip(&entry, ru);
        assert!(tip.contains(ru.tooltip_info_hash_prefix));
        assert!(tip.contains(ru.tooltip_magnet_prefix));
        assert!(!tip.contains("Info hash:"));
        assert!(!tip.contains("Magnet:"));
    }

    #[test]
    fn magnet_bar_fits_russian_labels_at_960px_width() {
        let ctx = super::egui::Context::default();
        let ru = crate::ui::i18n::tr(crate::model::Language::Ru);
        let raw = super::egui::RawInput {
            screen_rect: Some(super::egui::Rect::from_min_size(
                super::egui::Pos2::ZERO,
                super::egui::vec2(960.0, 600.0),
            )),
            ..Default::default()
        };
        let mut magnet = String::new();
        let mut out = ctx.run_ui(raw, |ui| {
            let max_x = ui.available_rect_before_wrap().max.x;
            let mut right_rect = super::egui::Rect::NOTHING;
            super::egui::Sides::new()
                .shrink_left()
                .height(28.0)
                .show(
                    ui,
                    |ui| {
                        ui.style_mut().wrap_mode = Some(super::egui::TextWrapMode::Extend);
                        ui.label(ru.magnet_uri_label);
                        let w = ui.available_width().max(120.0);
                        ui.add(super::egui::TextEdit::singleline(&mut magnet).desired_width(w));
                    },
                    |ui| {
                        ui.style_mut().wrap_mode = Some(super::egui::TextWrapMode::Extend);
                        let _ = super::ghost_button(ui, true, ru.browse_torrent_button);
                        let _ = super::primary_button(ui, true, ru.open_add_button);
                        right_rect = ui.min_rect();
                    },
                );
            assert!(
                right_rect.max.x <= max_x + 1.0,
                "Russian magnet bar overflowed 960px width: {} > {}",
                right_rect.max.x,
                max_x
            );
        });
        out.textures_delta.clear();
    }
}
