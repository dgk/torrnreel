use crate::app::TorrNReelApp;
use crate::model::{DownloadStatus, FileKind, TorrentFileInfo, TorrentState};
use crate::torrent_engine::TorrentEngine;
use crate::ui::{
    self,
    components::{
        BadgeTone, app_header_bar, badge, card_frame, danger_button, empty_state, ghost_button,
        primary_button, search_input,
    },
    i18n, theme,
};
use eframe::egui;
use std::path::Path;

/// Quick filter pills for Level 2 `FilesView`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilesFilter {
    #[default]
    All,
    Cached,
    Clipped,
}

/// Ephemeral UI state owned by Level 2 `FilesView`.
#[derive(Debug, Default)]
pub struct FilesUiState {
    pub search_query: String,
    pub filter: FilesFilter,
}

/// Filters `videos` by `filter` (`All`, `Cached`, `Clipped`) and case-insensitive substring `query`.
pub fn filter_video_files<'a>(
    videos: &'a [TorrentFileInfo],
    torrent_state: Option<&TorrentState>,
    query: &str,
    filter: FilesFilter,
) -> Vec<&'a TorrentFileInfo> {
    let needle = query.trim().to_lowercase();
    videos
        .iter()
        .filter(|video| {
            let v_state = torrent_state
                .and_then(|state| state.videos.iter().find(|v| v.file_id == video.file_id));
            let matches_filter = match filter {
                FilesFilter::All => true,
                FilesFilter::Cached => {
                    v_state.is_some_and(|v| v.is_fully_downloaded || !v.segments.is_empty())
                }
                FilesFilter::Clipped => v_state.is_some_and(|v| !v.clips.is_empty()),
            };
            if !matches_filter {
                return false;
            }
            if needle.is_empty() {
                return true;
            }
            video
                .relative_path
                .to_string_lossy()
                .to_lowercase()
                .contains(&needle)
        })
        .collect()
}

fn split_folder_and_filename(path: &Path) -> (Option<String>, String) {
    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let folder = path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty());
    (folder, filename)
}

fn filter_pill(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    if selected {
        primary_button(ui, true, label).clicked()
    } else {
        ghost_button(ui, true, label).clicked()
    }
}

/// Renders Level 2: Video Files List view for multi-video torrents.
pub fn show(ui: &mut egui::Ui, app: &mut TorrNReelApp) {
    let lang = app.settings.language;
    let tr = i18n::tr(lang);

    let Some(opened) = app.opened_torrent.clone() else {
        if empty_state(ui, tr.no_torrent_open, "", Some(tr.back_to_library)) {
            app.back_to_library();
        }
        return;
    };

    let video_count = opened
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Video)
        .count();
    let subtitle_count = opened
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Subtitle)
        .count();
    let stats = app.engine.torrent_stats(&opened.info_hash);

    let header_title = format!("/ {}", opened.name);
    let header = app_header_bar(
        ui,
        &header_title,
        Some(tr.back_to_library),
        tr.settings_button,
        |ui| {
            badge(
                ui,
                &i18n::videos_subtitles_summary(lang, video_count, subtitle_count),
                BadgeTone::Neutral,
            );
            if let Some(st) = &stats {
                let tone = if st.connected_peers > 0 {
                    BadgeTone::Sky
                } else {
                    BadgeTone::Neutral
                };
                badge(
                    ui,
                    &i18n::peers_speed(lang, st.connected_peers, st.download_speed_mbps),
                    tone,
                );
            }
        },
    );

    if header.back_clicked {
        app.back_to_library();
        return;
    }
    if header.settings_clicked {
        app.open_settings_modal();
    }

    ui.add_space(10.0);

    let videos: Vec<_> = opened
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Video)
        .cloned()
        .collect();

    if videos.is_empty() {
        empty_state(ui, tr.no_videos_found, "", None);
        return;
    }

    let total_count = videos.len();
    let cached_count =
        filter_video_files(&videos, app.torrent_state.as_ref(), "", FilesFilter::Cached).len();
    let clipped_count =
        filter_video_files(&videos, app.torrent_state.as_ref(), "", FilesFilter::Clipped).len();

    ui.horizontal_wrapped(|ui| {
        search_input(
            ui,
            &mut app.files_ui.search_query,
            tr.files_search_hint,
            tr.clear,
            260.0,
        );
        ui.add_space(6.0);
        if filter_pill(
            ui,
            app.files_ui.filter == FilesFilter::All,
            &i18n::filter_all_count(lang, total_count),
        ) {
            app.files_ui.filter = FilesFilter::All;
        }
        if filter_pill(
            ui,
            app.files_ui.filter == FilesFilter::Cached,
            &i18n::filter_cached_count(lang, cached_count),
        ) {
            app.files_ui.filter = FilesFilter::Cached;
        }
        if filter_pill(
            ui,
            app.files_ui.filter == FilesFilter::Clipped,
            &i18n::filter_clipped_count(lang, clipped_count),
        ) {
            app.files_ui.filter = FilesFilter::Clipped;
        }
    });

    ui.add_space(10.0);

    let filtered = filter_video_files(
        &videos,
        app.torrent_state.as_ref(),
        &app.files_ui.search_query,
        app.files_ui.filter,
    );

    if filtered.is_empty() {
        if empty_state(
            ui,
            tr.files_no_match_title,
            tr.files_no_match_body,
            Some(tr.reset_filter),
        ) {
            app.files_ui.search_query.clear();
            app.files_ui.filter = FilesFilter::All;
        }
        return;
    }

    let mut open_file_id: Option<usize> = None;
    let mut toggle_full_download: Option<(usize, bool)> = None;

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for video in filtered {
                let v_state = app
                    .torrent_state
                    .as_ref()
                    .and_then(|s| s.videos.iter().find(|v| v.file_id == video.file_id));

                let is_fully_downloaded = v_state.is_some_and(|v| v.is_fully_downloaded);
                let duration_text = v_state
                    .and_then(|v| v.probe.as_ref())
                    .map(|p| ui::format_ms(p.duration_ms))
                    .unwrap_or_else(|| tr.not_probed.to_string());
                let seg_count = v_state.map_or(0, |v| v.segments.len());
                let clip_count = v_state.map_or(0, |v| v.clips.len());

                let full_task_id =
                    TorrentEngine::full_download_task_id(&opened.info_hash, video.file_id);
                let running_progress = app
                    .active_downloads
                    .iter()
                    .find(|t| t.task_id == full_task_id)
                    .and_then(|t| match t.status {
                        DownloadStatus::Running { progress } => Some(progress),
                        _ => None,
                    });
                let is_full_running = running_progress.is_some()
                    || app
                        .engine
                        .is_full_download_active(&opened.info_hash, video.file_id);

                let (folder_path, file_name) = split_folder_and_filename(&video.relative_path);
                let full_rel_path = video.relative_path.to_string_lossy().into_owned();

                card_frame(ui).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if let Some(folder) = &folder_path {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(folder)
                                    .small()
                                    .color(theme::TEXT_MUTED),
                            )
                            .truncate(),
                        );
                    }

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
                                            egui::RichText::new(&file_name)
                                                .strong()
                                                .size(14.5)
                                                .color(theme::TEXT_PRIMARY),
                                        )
                                        .truncate()
                                        .sense(egui::Sense::click()),
                                    )
                                    .on_hover_text(&full_rel_path);
                                if title_resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                title_resp.clicked()
                            },
                            |ui| {
                                let open_btn = primary_button(ui, true, tr.open).clicked();
                                if !is_fully_downloaded {
                                    if is_full_running {
                                        if danger_button(ui, true, tr.stop).clicked() {
                                            toggle_full_download = Some((video.file_id, false));
                                        }
                                    } else if ghost_button(ui, true, tr.download_full).clicked() {
                                        toggle_full_download = Some((video.file_id, true));
                                    }
                                }
                                open_btn
                            },
                        );
                    if title_clicked || open_clicked {
                        open_file_id = Some(video.file_id);
                    }

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        badge(ui, &ui::format_bytes(video.size_bytes), BadgeTone::Neutral);
                        badge(ui, &duration_text, BadgeTone::Neutral);
                        badge(
                            ui,
                            &i18n::segments_count(lang, seg_count),
                            if seg_count > 0 {
                                BadgeTone::Sky
                            } else {
                                BadgeTone::Neutral
                            },
                        );
                        badge(
                            ui,
                            &i18n::clips_count(lang, clip_count),
                            if clip_count > 0 {
                                BadgeTone::Amber
                            } else {
                                BadgeTone::Neutral
                            },
                        );

                        if is_fully_downloaded {
                            badge(ui, tr.full_100_badge, BadgeTone::Green);
                        } else if let Some(progress) = running_progress {
                            ui.add(
                                egui::ProgressBar::new(progress.clamp(0.0, 1.0))
                                    .desired_width(130.0)
                                    .text(format!("{:.0}%", progress * 100.0)),
                            );
                        } else if is_full_running {
                            badge(ui, tr.starting, BadgeTone::Sky);
                        } else {
                            badge(ui, tr.on_demand, BadgeTone::Neutral);
                        }
                    });
                });
                ui.add_space(6.0);
            }
        });

    if let Some(file_id) = open_file_id {
        app.open_video_in_player(file_id);
    }

    if let Some((file_id, start)) = toggle_full_download {
        if start {
            app.start_full_download(&opened.info_hash, file_id);
        } else {
            app.stop_full_download(&opened.info_hash, file_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FilesFilter, filter_video_files, split_folder_and_filename};
    use crate::model::{
        ClipRecord, FileKind, SegmentRecord, TorrentFileInfo, TorrentState, VideoFileState,
    };
    use chrono::Utc;
    use std::path::{Path, PathBuf};

    #[test]
    fn files_filter_supports_all_cached_clipped_and_search() {
        let videos = vec![
            TorrentFileInfo {
                file_id: 0,
                relative_path: PathBuf::from("S01/E01.mkv"),
                size_bytes: 100,
                kind: FileKind::Video,
            },
            TorrentFileInfo {
                file_id: 1,
                relative_path: PathBuf::from("S01/E02.mkv"),
                size_bytes: 200,
                kind: FileKind::Video,
            },
            TorrentFileInfo {
                file_id: 2,
                relative_path: PathBuf::from("Extras/Bonus.mkv"),
                size_bytes: 50,
                kind: FileKind::Video,
            },
        ];
        let state = TorrentState {
            info_hash: "abc".into(),
            videos: vec![
                VideoFileState {
                    file_id: 0,
                    relative_path: PathBuf::from("S01/E01.mkv"),
                    size_bytes: 100,
                    probe: None,
                    selected_subtitle_file_id: None,
                    selected_embedded_subtitle_index: None,
                    is_fully_downloaded: false,
                    segments: vec![SegmentRecord {
                        id: "s1".into(),
                        start_ms: 0,
                        end_ms: 1000,
                        file_name: "s1.mkv".into(),
                    }],
                    clips: vec![],
                },
                VideoFileState {
                    file_id: 1,
                    relative_path: PathBuf::from("S01/E02.mkv"),
                    size_bytes: 200,
                    probe: None,
                    selected_subtitle_file_id: None,
                    selected_embedded_subtitle_index: None,
                    is_fully_downloaded: true,
                    segments: vec![],
                    clips: vec![ClipRecord {
                        id: "c1".into(),
                        title: "Clip".into(),
                        start_ms: 0,
                        end_ms: 500,
                        audio_stream_index: 0,
                        exported_mp4_path: None,
                        export_outdated: false,
                        copied_to_clipboard: false,
                        updated_at: Utc::now(),
                    }],
                },
            ],
        };

        assert_eq!(
            filter_video_files(&videos, Some(&state), "", FilesFilter::All).len(),
            3
        );
        assert_eq!(
            filter_video_files(&videos, Some(&state), "", FilesFilter::Cached)
                .iter()
                .map(|v| v.file_id)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert_eq!(
            filter_video_files(&videos, Some(&state), "", FilesFilter::Clipped)
                .iter()
                .map(|v| v.file_id)
                .collect::<Vec<_>>(),
            vec![1]
        );
        assert_eq!(
            filter_video_files(&videos, Some(&state), "bonus", FilesFilter::All)
                .iter()
                .map(|v| v.file_id)
                .collect::<Vec<_>>(),
            vec![2]
        );
    }

    #[test]
    fn split_folder_and_filename_handles_nested_and_root_paths() {
        assert_eq!(
            split_folder_and_filename(Path::new("Season 01/Episode 01.mkv")),
            (Some("Season 01".to_string()), "Episode 01.mkv".to_string())
        );
        assert_eq!(
            split_folder_and_filename(Path::new("Movie.mkv")),
            (None, "Movie.mkv".to_string())
        );
    }
}
