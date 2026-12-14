use crate::app::TorrNReelApp;
use crate::ui;
use eframe::egui;

/// Renders Level 1: Torrent Library view.
pub fn show(ui: &mut egui::Ui, app: &mut TorrNReelApp) {
    ui.horizontal(|ui| {
        ui.heading("Torrent Library");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Settings").clicked() {
                app.open_settings_modal();
            }
        });
    });

    ui.add_space(8.0);

    let is_busy = app.opening_torrent.is_some();

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label("Magnet URI:");
            let edit_resp = ui.add_enabled(
                !is_busy,
                egui::TextEdit::singleline(&mut app.magnet_input)
                    .desired_width((ui.available_width() - 250.0).max(180.0))
                    .hint_text("magnet:?xt=urn:btih:..."),
            );

            let can_open_magnet = !is_busy && !app.magnet_input.trim().is_empty();
            let enter_pressed =
                edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui
                .add_enabled(can_open_magnet, egui::Button::new("Open / Add"))
                .clicked()
                || (enter_pressed && can_open_magnet)
            {
                let uri = app.magnet_input.trim().to_string();
                app.open_magnet_uri(uri);
            }

            if ui
                .add_enabled(!is_busy, egui::Button::new("Browse .torrent"))
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Torrent files", &["torrent"])
                    .pick_file()
            {
                app.open_torrent_file(path);
            }
        });

        if let Some(status) = &app.opening_torrent {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(status);
            });
        }
    });

    ui.add_space(12.0);

    if app.library.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(
                "No torrents in library yet. Paste a magnet URI or browse a .torrent file above.",
            );
        });
        return;
    }

    let entries = app.library.clone();
    let mut open_hash: Option<String> = None;
    let mut remove_action: Option<(String, bool)> = None;

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Grid::new("library_table")
                .num_columns(5)
                .striped(true)
                .spacing([16.0, 8.0])
                .min_col_width(60.0)
                .show(ui, |ui| {
                    ui.strong("Name");
                    ui.strong("Videos");
                    ui.strong("Disk Cache");
                    ui.strong("Clips");
                    ui.strong("Actions");
                    ui.end_row();

                    for entry in &entries {
                        let cache_bytes = app
                            .cache_bytes_by_hash
                            .get(&entry.info_hash)
                            .copied()
                            .unwrap_or(0);

                        ui.vertical(|ui| {
                            ui.strong(&entry.name);
                            ui.small(format!("Info hash: {}", entry.info_hash));
                        });
                        ui.label(entry.video_count.to_string());
                        ui.label(ui::format_bytes(cache_bytes));
                        ui.label(entry.clip_count.to_string());

                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!is_busy, egui::Button::new("Open"))
                                .clicked()
                            {
                                open_hash = Some(entry.info_hash.clone());
                            }

                            let mut delete_cache =
                                app.delete_cache_on_remove.contains(&entry.info_hash);
                            if ui
                                .add_enabled(!is_busy, egui::Button::new("Remove"))
                                .clicked()
                            {
                                remove_action = Some((entry.info_hash.clone(), delete_cache));
                            }
                            if ui
                                .checkbox(&mut delete_cache, "Delete disk cache")
                                .changed()
                            {
                                if delete_cache {
                                    app.delete_cache_on_remove.insert(entry.info_hash.clone());
                                } else {
                                    app.delete_cache_on_remove.remove(&entry.info_hash);
                                }
                            }
                        });
                        ui.end_row();
                    }
                });
        });

    if let Some(hash) = open_hash
        && let Some(entry) = entries.into_iter().find(|e| e.info_hash == hash)
    {
        app.open_library_entry(&entry);
    }

    if let Some((hash, delete_cache)) = remove_action {
        app.remove_library_entry(&hash, delete_cache);
    }
}
