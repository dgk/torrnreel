use crate::ui::theme;
use eframe::egui::{self, Color32, CornerRadius, Margin, Stroke};

/// Semantic color tone for [`badge`] pills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Sky,
    Amber,
    Green,
    Yellow,
    Red,
}

impl BadgeTone {
    fn colors(self) -> (Color32, Color32, Color32) {
        match self {
            Self::Neutral => (theme::BG_PANEL, theme::BORDER, theme::TEXT_MUTED),
            Self::Sky => (
                Color32::from_rgba_unmultiplied(0x02, 0x84, 0xC7, 36),
                theme::ACCENT,
                theme::ACCENT_BRIGHT,
            ),
            Self::Amber => (theme::CLIP_AMBER_DIM, theme::CLIP_AMBER, theme::CLIP_AMBER),
            Self::Green => (
                Color32::from_rgba_unmultiplied(0x4A, 0xDE, 0x80, 32),
                theme::SUCCESS,
                theme::SUCCESS,
            ),
            Self::Yellow => (
                Color32::from_rgba_unmultiplied(0xFA, 0xCC, 0x15, 32),
                theme::WARNING,
                theme::WARNING,
            ),
            Self::Red => (
                Color32::from_rgba_unmultiplied(0xF8, 0x71, 0x71, 36),
                theme::DANGER,
                theme::DANGER,
            ),
        }
    }
}

/// Renders a compact rounded status badge pill.
pub fn badge(ui: &mut egui::Ui, text: &str, tone: BadgeTone) {
    let (fill, border, fg) = tone.colors();
    egui::Frame::NONE
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).small().color(fg));
        });
}

#[derive(Clone, Copy)]
struct ButtonStateColors {
    fill: Color32,
    border: Color32,
    text: Color32,
}

#[derive(Clone, Copy)]
struct ButtonPalette {
    inactive: ButtonStateColors,
    hovered: ButtonStateColors,
    active: ButtonStateColors,
}

fn apply_button_widget_visuals(
    visuals: &mut egui::style::WidgetVisuals,
    colors: ButtonStateColors,
    radius: CornerRadius,
) {
    visuals.bg_fill = colors.fill;
    visuals.weak_bg_fill = colors.fill;
    visuals.bg_stroke = Stroke::new(1.0, colors.border);
    visuals.fg_stroke = Stroke::new(1.0, colors.text);
    visuals.corner_radius = radius;
}

fn styled_button(
    ui: &mut egui::Ui,
    enabled: bool,
    label: &str,
    palette: ButtonPalette,
) -> egui::Response {
    let radius = CornerRadius::same(6);
    let disabled = ButtonStateColors {
        fill: theme::BG_PANEL,
        border: theme::BORDER,
        text: theme::TEXT_MUTED,
    };
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        apply_button_widget_visuals(&mut widgets.noninteractive, disabled, radius);
        apply_button_widget_visuals(&mut widgets.inactive, palette.inactive, radius);
        apply_button_widget_visuals(&mut widgets.hovered, palette.hovered, radius);
        apply_button_widget_visuals(&mut widgets.active, palette.active, radius);

        let button = egui::Button::new(label)
            .corner_radius(radius)
            .wrap_mode(egui::TextWrapMode::Extend);
        ui.add_enabled(enabled, button)
    })
    .inner
}

/// Renders a primary sky-accented action button.
pub fn primary_button(ui: &mut egui::Ui, enabled: bool, label: &str) -> egui::Response {
    styled_button(
        ui,
        enabled,
        label,
        ButtonPalette {
            inactive: ButtonStateColors {
                fill: theme::ACCENT,
                border: theme::ACCENT_BRIGHT,
                text: Color32::WHITE,
            },
            hovered: ButtonStateColors {
                fill: Color32::from_rgb(0x0E, 0x98, 0xDC),
                border: Color32::from_rgb(0x7D, 0xD3, 0xFC),
                text: Color32::WHITE,
            },
            active: ButtonStateColors {
                fill: Color32::from_rgb(0x03, 0x69, 0xA1),
                border: Color32::WHITE,
                text: Color32::WHITE,
            },
        },
    )
}

/// Renders a subtle bordered secondary/ghost action button.
pub fn ghost_button(ui: &mut egui::Ui, enabled: bool, label: &str) -> egui::Response {
    styled_button(
        ui,
        enabled,
        label,
        ButtonPalette {
            inactive: ButtonStateColors {
                fill: theme::BG_PANEL,
                border: theme::BORDER,
                text: theme::TEXT_PRIMARY,
            },
            hovered: ButtonStateColors {
                fill: theme::BG_CARD_HOVER,
                border: theme::ACCENT_BRIGHT,
                text: theme::TEXT_PRIMARY,
            },
            active: ButtonStateColors {
                fill: theme::ACCENT,
                border: theme::ACCENT_BRIGHT,
                text: Color32::WHITE,
            },
        },
    )
}

/// Renders a destructive crimson-accented action button.
pub fn danger_button(ui: &mut egui::Ui, enabled: bool, label: &str) -> egui::Response {
    styled_button(
        ui,
        enabled,
        label,
        ButtonPalette {
            inactive: ButtonStateColors {
                fill: Color32::from_rgb(0x3B, 0x18, 0x1B),
                border: theme::DANGER,
                text: Color32::from_rgb(0xFE, 0xCA, 0xCA),
            },
            hovered: ButtonStateColors {
                fill: Color32::from_rgb(0x52, 0x1E, 0x23),
                border: Color32::from_rgb(0xFC, 0xA5, 0xA5),
                text: Color32::WHITE,
            },
            active: ButtonStateColors {
                fill: Color32::from_rgb(0x7F, 0x1D, 0x1D),
                border: Color32::from_rgb(0xFE, 0xCA, 0xCA),
                text: Color32::WHITE,
            },
        },
    )
}

/// Renders a single-line search box with an inline clear button when non-empty.
///
/// Returns `true` if the query text was edited or cleared.
pub fn search_input(
    ui: &mut egui::Ui,
    query: &mut String,
    hint: &str,
    clear_label: &str,
    width: f32,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let edit = ui.add(
            egui::TextEdit::singleline(query)
                .desired_width(width)
                .hint_text(hint),
        );
        changed |= edit.changed();
        if !query.is_empty() && ghost_button(ui, true, clear_label).clicked() {
            query.clear();
            changed = true;
        }
    });
    changed
}

/// Returns the standard NLE Graphite elevated card frame.
pub fn card_frame(_ui: &egui::Ui) -> egui::Frame {
    egui::Frame::NONE
        .fill(theme::BG_CARD)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(12))
}

/// Renders a centered empty-state message card with an optional primary action button.
///
/// Returns `true` if the optional action button was clicked.
pub fn empty_state(
    ui: &mut egui::Ui,
    title: &str,
    body: &str,
    action_label: Option<&str>,
) -> bool {
    let mut action_clicked = false;
    card_frame(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.add_space(16.0);
            ui.label(
                egui::RichText::new(title)
                    .heading()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.add_space(4.0);
            ui.label(egui::RichText::new(body).color(theme::TEXT_MUTED));
            if let Some(label) = action_label {
                ui.add_space(10.0);
                action_clicked = primary_button(ui, true, label).clicked();
            }
            ui.add_space(16.0);
        });
    });
    action_clicked
}

/// Click outcomes produced by [`app_header_bar`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeaderBarResponse {
    pub back_clicked: bool,
    pub settings_clicked: bool,
}

/// Renders the shared top navigation bar with optional back button, screen title,
/// right-aligned custom widgets, and the Settings button.
pub fn app_header_bar(
    ui: &mut egui::Ui,
    title: &str,
    back_label: Option<&str>,
    settings_label: &str,
    add_right: impl FnOnce(&mut egui::Ui),
) -> HeaderBarResponse {
    let mut response = HeaderBarResponse::default();
    egui::Frame::NONE
        .fill(theme::BG_PANEL)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            let row_height = ui.spacing().interact_size.y.max(28.0);
            egui::Sides::new()
                .shrink_left()
                .truncate()
                .height(row_height)
                .show(
                    ui,
                    |ui| {
                        if let Some(back) = back_label {
                            let prev_wrap = ui.style().wrap_mode;
                            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                            if ghost_button(ui, true, back).clicked() {
                                response.back_clicked = true;
                            }
                            ui.style_mut().wrap_mode = prev_wrap;
                        }
                        let title_resp = ui.add(
                            egui::Label::new(
                                egui::RichText::new(title)
                                    .heading()
                                    .strong()
                                    .color(theme::TEXT_PRIMARY),
                            )
                            .truncate(),
                        );
                        if title.chars().count() > 40 {
                            title_resp.on_hover_text(title);
                        }
                    },
                    |ui| {
                        if ghost_button(ui, true, settings_label).clicked() {
                            response.settings_clicked = true;
                        }
                        add_right(ui);
                    },
                );
        });
    response
}

/// Visual style for an action button in [`confirm_modal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmActionStyle {
    Primary,
    Ghost,
    Danger,
}

/// Action button descriptor for [`confirm_modal`].
#[derive(Debug, Clone, Copy)]
pub struct ConfirmAction<'a> {
    pub label: &'a str,
    pub style: ConfirmActionStyle,
}

/// Result returned each frame by [`confirm_modal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmModalOutcome {
    Open,
    Cancelled,
    Action(usize),
}

/// Renders a centered modal confirmation dialog with dimmed backdrop, title, message,
/// a cancel button, and one or more action buttons.
pub fn confirm_modal(
    ctx: &egui::Context,
    id: impl std::hash::Hash + std::fmt::Debug,
    title: &str,
    message: &str,
    cancel_label: &str,
    actions: &[ConfirmAction<'_>],
) -> ConfirmModalOutcome {
    let mut outcome = ConfirmModalOutcome::Open;

    let modal_resp = egui::Modal::new(egui::Id::unique(id))
        .frame(
            egui::Frame::NONE
                .fill(theme::BG_PANEL)
                .stroke(Stroke::new(1.0, theme::BORDER))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(16)),
        )
        .backdrop_color(Color32::from_black_alpha(165))
        .show(ctx, |ui| {
            ui.set_min_width(360.0);
            ui.set_max_width(480.0);
            ui.label(
                egui::RichText::new(title)
                    .heading()
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            ui.label(egui::RichText::new(message).color(theme::TEXT_MUTED));
            ui.add_space(14.0);
            ui.separator();
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (idx, action) in actions.iter().enumerate().rev() {
                    let clicked = match action.style {
                        ConfirmActionStyle::Primary => primary_button(ui, true, action.label),
                        ConfirmActionStyle::Ghost => ghost_button(ui, true, action.label),
                        ConfirmActionStyle::Danger => danger_button(ui, true, action.label),
                    }
                    .clicked();
                    if clicked {
                        outcome = ConfirmModalOutcome::Action(idx);
                    }
                }
                if ghost_button(ui, true, cancel_label).clicked() {
                    outcome = ConfirmModalOutcome::Cancelled;
                }
            });
        });

    if outcome == ConfirmModalOutcome::Open && modal_resp.should_close() {
        outcome = ConfirmModalOutcome::Cancelled;
    }

    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FontSource;

    fn run_ui_frame(build: impl FnMut(&mut egui::Ui)) {
        let ctx = egui::Context::default();
        theme::apply(&ctx, FontSource::Bundled);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 720.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, build);
        out.textures_delta.clear();
    }

    #[test]
    fn shared_components_render_without_panicking() {
        let mut query = "clip".to_string();
        run_ui_frame(|ui| {
            let header = app_header_bar(ui, "Torrent Library", Some("← Back"), "Settings", |ui| {
                badge(ui, "2 videos", BadgeTone::Sky);
            });
            assert!(!header.back_clicked);
            assert!(!header.settings_clicked);

            let changed = search_input(ui, &mut query, "Search...", "Clear", 220.0);
            assert!(!changed);

            card_frame(ui).show(ui, |ui| {
                badge(ui, "Neutral", BadgeTone::Neutral);
                badge(ui, "Amber", BadgeTone::Amber);
                badge(ui, "Green", BadgeTone::Green);
                badge(ui, "Yellow", BadgeTone::Yellow);
                badge(ui, "Red", BadgeTone::Red);
                let _ = primary_button(ui, true, "Save");
                let _ = ghost_button(ui, false, "Disabled");
                let _ = danger_button(ui, true, "Delete");
            });

            let action_clicked = empty_state(
                ui,
                "Nothing here",
                "Try resetting filters.",
                Some("Reset filter"),
            );
            assert!(!action_clicked);

            let modal_outcome = confirm_modal(
                ui.ctx(),
                "test_confirm_modal",
                "Delete Clip",
                "Delete clip \"Intro\"?",
                "Cancel",
                &[ConfirmAction {
                    label: "Delete Clip",
                    style: ConfirmActionStyle::Danger,
                }],
            );
            assert_eq!(modal_outcome, ConfirmModalOutcome::Open);
        });
    }

    #[test]
    fn confirm_modal_returns_cancelled_on_escape() {
        let ctx = egui::Context::default();
        theme::apply(&ctx, FontSource::Bundled);
        let base_input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 720.0),
            )),
            ..Default::default()
        };

        let render = |raw: egui::RawInput| -> ConfirmModalOutcome {
            let mut outcome = ConfirmModalOutcome::Open;
            let mut out = ctx.run_ui(raw, |ui| {
                outcome = confirm_modal(
                    ui.ctx(),
                    "escape_confirm_modal",
                    "Remove Torrent",
                    "Remove from library?",
                    "Cancel",
                    &[
                        ConfirmAction {
                            label: "Remove from library",
                            style: ConfirmActionStyle::Ghost,
                        },
                        ConfirmAction {
                            label: "Remove & Delete Cache",
                            style: ConfirmActionStyle::Danger,
                        },
                    ],
                );
            });
            out.textures_delta.clear();
            outcome
        };

        // Frame 1 registers the modal layer; Frame 2 handles Escape as the topmost modal.
        assert_eq!(render(base_input()), ConfirmModalOutcome::Open);

        let mut esc_input = base_input();
        esc_input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        assert_eq!(render(esc_input), ConfirmModalOutcome::Cancelled);
    }

    #[test]
    fn app_header_bar_truncates_long_title_without_overflowing() {
        let long_title = "Very.Long.Torrent.Name.With.Many.Segments.1080p.BluRay.REMUX.DTS-HD.MA.5.1-GROUP.".repeat(3);
        run_ui_frame(|ui| {
            let max_x = ui.available_rect_before_wrap().max.x;
            let mut right_rect = egui::Rect::NOTHING;
            let resp = app_header_bar(ui, &long_title, Some("← Library"), "Settings", |ui| {
                badge(ui, "Peers: 12 • 4.50 MB/s", BadgeTone::Sky);
                right_rect = ui.min_rect();
            });
            assert!(!resp.back_clicked);
            assert!(!resp.settings_clicked);
            assert!(
                right_rect.max.x <= max_x + 1.0,
                "right header widgets overflowed: {} > {}",
                right_rect.max.x,
                max_x
            );
        });
    }

    #[test]
    fn styled_button_scopes_distinct_hover_and_active_visuals() {
        run_ui_frame(|ui| {
            let before_inactive = ui.visuals().widgets.inactive.weak_bg_fill;
            let _ = primary_button(ui, true, "Save");
            let _ = ghost_button(ui, true, "Cancel");
            let _ = danger_button(ui, true, "Delete");
            // Parent ui visuals must remain unmodified after scoped styled buttons.
            assert_eq!(ui.visuals().widgets.inactive.weak_bg_fill, before_inactive);

            ui.scope(|ui| {
                let mut widgets = ui.visuals().widgets.clone();
                apply_button_widget_visuals(
                    &mut widgets.inactive,
                    ButtonStateColors {
                        fill: theme::ACCENT,
                        border: theme::ACCENT_BRIGHT,
                        text: Color32::WHITE,
                    },
                    CornerRadius::same(6),
                );
                apply_button_widget_visuals(
                    &mut widgets.hovered,
                    ButtonStateColors {
                        fill: Color32::from_rgb(0x0E, 0x98, 0xDC),
                        border: Color32::from_rgb(0x7D, 0xD3, 0xFC),
                        text: Color32::WHITE,
                    },
                    CornerRadius::same(6),
                );
                apply_button_widget_visuals(
                    &mut widgets.active,
                    ButtonStateColors {
                        fill: Color32::from_rgb(0x03, 0x69, 0xA1),
                        border: Color32::WHITE,
                        text: Color32::WHITE,
                    },
                    CornerRadius::same(6),
                );
                assert_ne!(widgets.inactive.weak_bg_fill, widgets.hovered.weak_bg_fill);
                assert_ne!(widgets.hovered.weak_bg_fill, widgets.active.weak_bg_fill);
                assert_ne!(widgets.inactive.bg_stroke, widgets.hovered.bg_stroke);
            });
        });
    }
}
