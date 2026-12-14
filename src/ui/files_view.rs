use crate::app::TorrNReelApp;
use crate::model::{DownloadStatus, FileKind};
use crate::torrent_engine::TorrentEngine;
use crate::ui;
use eframe::egui;

/// Renders Level 2: Video Files List view for multi-video torrents.
pub fn show(ui: &mut egui::Ui, app: &mut TorrNReelApp) {
    let Some(opened) = app.opened_torrent.clone() else {
        ui.label("No torrent is currently open.");
        if ui.button("← Library").clicked() {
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

    ui.horizontal(|ui| {
        if ui.button("← Library").clicked() {
            app.back_to_library();
            return;
        }
        ui.heading(&opened.name);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Settings").clicked() {
                app.open_settings_modal();
            }
            if let Some(st) = &stats {
                ui.label(format!(
                    "Peers: {} | Down: {:.2} MB/s",
                    st.connected_peers, st.download_speed_mbps
                ));
            }
            ui.label(format!(
                "{video_count} videos • {subtitle_count} subtitles"
            ));
        });
    });

    ui.separator();

    let videos: Vec<_> = opened
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Video)
        .cloned()
        .collect();

    if videos.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label("No supported video files were found in this torrent.");
        });
        return;
    }

    let mut open_file_id: Option<usize> = None;
    let mut toggle_full_download: Option<(usize, bool)> = None;

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Grid::new("files_table")
                .num_columns(7)
                .striped(true)
                .spacing([14.0, 8.0])
                .min_col_width(50.0)
                .show(ui, |ui| {
                    ui.strong("Video File");
                    ui.strong("Size");
                    ui.strong("Duration");
                    ui.strong("Segments");
                    ui.strong("Clips");
                    ui.strong("Full Download");
                    ui.strong("Actions");
                    ui.end_row();

                    for video in &videos {
                        let v_state = app
                            .torrent_state
                            .as_ref()
                            .and_then(|s| s.videos.iter().find(|v| v.file_id == video.file_id));

                        let is_fully_downloaded =
                            v_state.is_some_and(|v| v.is_fully_downloaded);
                        let duration_text = v_state
                            .and_then(|v| v.probe.as_ref())
                            .map(|p| ui::format_ms(p.duration_ms))
                            .unwrap_or_else(|| "Not probed".to_string());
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

                        if ui
                            .link(video.relative_path.to_string_lossy().as_ref())
                            .clicked()
                        {
                            open_file_id = Some(video.file_id);
                        }
                        ui.label(ui::format_bytes(video.size_bytes));
                        ui.label(duration_text);
                        ui.label(seg_count.to_string());
                        ui.label(clip_count.to_string());

                        if is_fully_downloaded {
                            ui.label("Complete (100%)");
                        } else if let Some(progress) = running_progress {
                            ui.add(
                                egui::ProgressBar::new(progress.clamp(0.0, 1.0))
                                    .desired_width(110.0)
                                    .text(format!("{:.0}%", progress * 100.0)),
                            );
                        } else if is_full_running {
                            ui.label("Starting...");
                        } else {
                            ui.label("On-demand");
                        }

                        ui.horizontal(|ui| {
                            if ui.button("Open").clicked() {
                                open_file_id = Some(video.file_id);
                            }
                            if !is_fully_downloaded {
                                if is_full_running {
                                    if ui.button("Stop").clicked() {
                                        toggle_full_download = Some((video.file_id, false));
                                    }
                                } else if ui.button("Download Full").clicked() {
                                    toggle_full_download = Some((video.file_id, true));
                                }
                            }
                        });
                        ui.end_row();
                    }
                });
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
