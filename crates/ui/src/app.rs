// SPDX-License-Identifier: GPL-3.0-or-later

//! The eframe settings window.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::Local;
use crossbeam_channel::Sender;
use eframe::egui;
use vrc_core::config::{
    BitrateMode, ColorRange, EncoderId, Fps, Language, ResolutionCap, TrackLayout,
};
use vrc_core::i18n::I18n;

use crate::model::{Field, SettingsModel, UiAction};
use crate::state::{ConnectionState, SharedGuiState};
use crate::theme;

const WINDOW_TITLE: &str = "VRC Stream Recorder";
const NOTO_SANS_JP: &str = "noto_sans_jp";

/// Shared handles between the GUI process session and the settings window.
#[derive(Clone)]
pub struct UiDeps {
    pub state: SharedGuiState,
    pub actions: Sender<UiAction>,
    pub i18n: Arc<RwLock<I18n>>,
    pub focus_requested: Arc<AtomicBool>,
    pub context: crate::SharedUiContext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Output,
    Audio,
    Osc,
    System,
    Diagnostics,
}

/// The settings window application.
pub struct SettingsApp {
    deps: UiDeps,
    model: SettingsModel,
    tab: Tab,
    pending_language: Option<Language>,
}

impl SettingsApp {
    /// Create the window from the GUI process's local state cache.
    pub fn new(cc: &eframe::CreationContext<'_>, deps: UiDeps) -> SettingsApp {
        Self::with_context(&cc.egui_ctx, deps)
    }

    fn with_context(ctx: &egui::Context, deps: UiDeps) -> SettingsApp {
        install_fonts(ctx);
        theme::apply(ctx);

        *deps
            .context
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ctx.clone());

        let state = deps
            .state
            .read()
            .map(|state| state.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone());
        let mut model = SettingsModel::new(
            state.config.clone(),
            state.snapshot.state.is_recording(),
        );
        model.apply_gui_state(&state);

        SettingsApp {
            deps,
            model,
            tab: Tab::Output,
            pending_language: None,
        }
    }

    fn send(&self, action: UiAction) {
        let _ = self.deps.actions.send(action);
    }

    fn field_enabled(&self, field: Field) -> bool {
        self.model.is_pipeline_field_enabled(field)
    }

    fn refresh_state(&mut self) {
        let state = self
            .deps
            .state
            .read()
            .map(|state| state.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone());
        self.model.apply_gui_state(&state);
    }

    fn header(&mut self, ctx: &egui::Context, i18n: &I18n) {
        egui::TopBottomPanel::top("settings_header").show(ctx, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.heading(WINDOW_TITLE);
                ui.add_space(12.0);

                let (color, label) = state_badge(&self.model.state_label, i18n);
                ui.label(
                    egui::RichText::new(format!("● {label}"))
                        .color(color)
                        .strong(),
                );

                if let Some(started_at) = self.model.started_at {
                    let elapsed = Local::now()
                        .signed_duration_since(started_at)
                        .num_seconds()
                        .max(0);
                    let time = format_elapsed(elapsed);
                    ui.label(i18n.tf("settings.elapsed", &[("time", &time)]));
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can_stop = self.model.can_stop();
                    let stop = ui.add_enabled(can_stop, egui::Button::new(i18n.t("settings.stop")));
                    if stop.clicked() {
                        self.send(UiAction::Stop);
                    }
                    let can_start = self.model.can_start();
                    let start =
                        ui.add_enabled(can_start, egui::Button::new(i18n.t("settings.start")));
                    if start.clicked() {
                        self.send(UiAction::Start);
                    }
                });
            });
            if self.model.pipeline_locked {
                ui.label(
                    egui::RichText::new(i18n.t("settings.recording_locked"))
                        .weak()
                        .small(),
                );
            }
            self.connection_banner(ui, i18n);
            ui.add_space(4.0);
        });
    }

    fn connection_banner(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        match &self.model.connection {
            ConnectionState::Connecting => {
                ui.label(
                    egui::RichText::new(i18n.t("settings.connection.connecting"))
                        .color(theme::WARNING),
                );
            }
            ConnectionState::Disconnected { reason } => {
                let reason = reason.clone();
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(
                            i18n.tf("settings.connection.disconnected", &[("reason", &reason)]),
                        )
                        .color(theme::ERROR),
                    );
                    if ui
                        .button(i18n.t("settings.connection.reconnect"))
                        .clicked()
                    {
                        self.send(UiAction::Reconnect);
                    }
                });
            }
            ConnectionState::Connected { .. } => {}
        }
        if let Some(error) = &self.model.operation_error {
            ui.label(
                egui::RichText::new(i18n.tf(
                    "settings.operation.failed",
                    &[("detail", error.as_str())],
                ))
                .color(theme::ERROR),
            );
        }
    }

    fn footer(&mut self, ctx: &egui::Context, i18n: &I18n) {
        egui::TopBottomPanel::bottom("settings_footer").show(ctx, |ui| {
            ui.add_space(4.0);
            if let Some(error) = &self.model.save_error {
                ui.label(
                    egui::RichText::new(i18n.tf(
                        "settings.save.failed",
                        &[("detail", error.as_str())],
                    ))
                    .color(theme::ERROR),
                );
            } else if self.model.save_pending() {
                ui.label(egui::RichText::new(i18n.t("settings.save.pending")).weak());
            }
            ui.horizontal(|ui| {
                if self.model.can_save() && !self.model.save_pending() {
                    ui.label(egui::RichText::new(i18n.t("settings.unsaved")).weak());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(i18n.t("settings.close")).clicked() {
                        self.send(UiAction::Close);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    let actions = self.deps.actions.clone();
                    let can_save = self.model.can_save() && !self.model.save_pending();
                    if ui
                        .add_enabled(can_save, egui::Button::new(i18n.t("settings.save")))
                        .clicked()
                    {
                        self.model.save(&actions);
                    }
                });
            });
            ui.add_space(2.0);
        });
    }

    fn central(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let tab = self.tab;
        ui.horizontal_wrapped(|ui| {
            tab_button(
                ui,
                &mut self.tab,
                Tab::Output,
                i18n.t("settings.tab.output"),
            );
            tab_button(ui, &mut self.tab, Tab::Audio, i18n.t("settings.tab.audio"));
            tab_button(ui, &mut self.tab, Tab::Osc, i18n.t("settings.tab.osc"));
            tab_button(
                ui,
                &mut self.tab,
                Tab::System,
                i18n.t("settings.tab.system"),
            );
            tab_button(
                ui,
                &mut self.tab,
                Tab::Diagnostics,
                i18n.t("settings.tab.diagnostics"),
            );
        });
        ui.separator();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if !self.model.errors.is_empty() {
                    egui::CollapsingHeader::new(
                        egui::RichText::new(i18n.t("settings.errors.heading")).color(theme::ERROR),
                    )
                    .default_open(true)
                    .show(ui, |ui| {
                        for error in &self.model.errors {
                            ui.monospace(format!("{}: {}", error.field, error.message));
                        }
                    });
                    ui.add_space(4.0);
                }

                match tab {
                    Tab::Output => self.output_tab(ui, i18n),
                    Tab::Audio => self.audio_tab(ui, i18n),
                    Tab::Osc => self.osc_tab(ui, i18n),
                    Tab::System => self.system_tab(ui, i18n),
                    Tab::Diagnostics => self.diagnostics_tab(ui, i18n),
                }
            });
    }

    fn output_tab(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        egui::Grid::new("settings_output_grid")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                let enabled = self.field_enabled(Field::OutputDir);
                let connected = self.model.is_connected();
                ui.label(i18n.t("settings.output.dir"));
                ui.horizontal(|ui| {
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.model.draft.output.dir)
                            .desired_width(320.0)
                            .hint_text(i18n.t("settings.output.dir_hint")),
                    );
                    if ui
                        .add_enabled(
                            connected,
                            egui::Button::new(i18n.t("settings.output.open_folder")),
                        )
                        .clicked()
                    {
                        self.send(UiAction::OpenFolder);
                    }
                });
                ui.end_row();

                let enabled = self.field_enabled(Field::FilenameTemplate);
                ui.label(i18n.t("settings.output.filename_template"));
                ui.add_enabled(
                    enabled,
                    egui::TextEdit::singleline(&mut self.model.draft.output.filename_template)
                        .desired_width(320.0)
                        .hint_text(i18n.t("settings.output.filename_hint")),
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::Fps);
                ui.label(i18n.t("settings.output.fps"));
                combo(
                    ui,
                    "settings_fps",
                    enabled,
                    &mut self.model.draft.output.fps,
                    &[(Fps::Fps30, "30 fps"), (Fps::Fps60, "60 fps")],
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::ResolutionCap);
                ui.label(i18n.t("settings.output.resolution"));
                combo(
                    ui,
                    "settings_resolution",
                    enabled,
                    &mut self.model.draft.output.resolution_cap,
                    &[
                        (
                            ResolutionCap::P720,
                            i18n.t("settings.output.resolution.720p"),
                        ),
                        (
                            ResolutionCap::P1080,
                            i18n.t("settings.output.resolution.1080p"),
                        ),
                        (
                            ResolutionCap::P1440,
                            i18n.t("settings.output.resolution.1440p"),
                        ),
                        (
                            ResolutionCap::P2160,
                            i18n.t("settings.output.resolution.2160p"),
                        ),
                    ],
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::ColorRange);
                ui.label(i18n.t("settings.output.color_range"));
                combo(
                    ui,
                    "settings_color_range",
                    enabled,
                    &mut self.model.draft.output.color_range,
                    &[
                        (
                            ColorRange::Limited,
                            i18n.t("settings.output.color_range.limited"),
                        ),
                        (ColorRange::Full, i18n.t("settings.output.color_range.full")),
                    ],
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::Bitrate);
                ui.label(i18n.t("settings.output.bitrate"));
                ui.horizontal(|ui| {
                    combo(
                        ui,
                        "settings_bitrate_mode",
                        enabled,
                        &mut self.model.draft.output.bitrate_mode,
                        &[
                            (BitrateMode::Auto, i18n.t("settings.output.bitrate.auto")),
                            (
                                BitrateMode::Manual,
                                i18n.t("settings.output.bitrate.manual"),
                            ),
                        ],
                    );
                    let manual = self.model.draft.output.bitrate_mode == BitrateMode::Manual;
                    ui.add_enabled(
                        enabled && manual,
                        egui::DragValue::new(&mut self.model.draft.output.bitrate_mbps)
                            .range(1.0..=200.0)
                            .speed(0.5)
                            .fixed_decimals(1)
                            .suffix(" Mbps"),
                    );
                });
                ui.end_row();

                let enabled = self.field_enabled(Field::Encoder);
                ui.label(i18n.t("settings.output.encoder"));
                combo(
                    ui,
                    "settings_encoder",
                    enabled,
                    &mut self.model.draft.output.encoder,
                    &[
                        (EncoderId::Auto, i18n.t("settings.output.encoder.auto")),
                        (EncoderId::X264, i18n.t("settings.output.encoder.x264")),
                        (EncoderId::Va, i18n.t("settings.output.encoder.va")),
                        (EncoderId::Nv, i18n.t("settings.output.encoder.nv")),
                        (EncoderId::Vulkan, i18n.t("settings.output.encoder.vulkan")),
                        (
                            EncoderId::NvD3d11,
                            i18n.t("settings.output.encoder.nvd3d11"),
                        ),
                        (EncoderId::Amf, i18n.t("settings.output.encoder.amf")),
                        (EncoderId::Qsv, i18n.t("settings.output.encoder.qsv")),
                        (EncoderId::Mf, i18n.t("settings.output.encoder.mf")),
                    ],
                );
                ui.end_row();
            });
    }

    fn audio_tab(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        egui::Grid::new("settings_audio_grid")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                let enabled = self.field_enabled(Field::AudioEnabled);
                ui.label(i18n.t("settings.audio.vrchat_enabled"));
                ui.add_enabled(
                    enabled,
                    egui::Checkbox::without_text(&mut self.model.draft.audio.vrchat_enabled),
                );
                ui.end_row();

                ui.label(i18n.t("settings.audio.mic_enabled"));
                ui.add_enabled(
                    enabled,
                    egui::Checkbox::without_text(&mut self.model.draft.audio.mic_enabled),
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::AudioSources);
                ui.label(i18n.t("settings.audio.vrchat_capture"));
                combo(
                    ui,
                    "settings_vrchat_capture",
                    enabled,
                    &mut self.model.draft.audio.vrchat_system_audio,
                    &[
                        (false, i18n.t("settings.audio.vrchat_capture.app")),
                        (true, i18n.t("settings.audio.vrchat_capture.system")),
                    ],
                );
                ui.end_row();

                ui.label(i18n.t("settings.audio.vrchat_source"));
                ui.add_enabled(
                    self.model.vrchat_source_enabled(),
                    egui::TextEdit::singleline(&mut self.model.draft.audio.vrchat_source)
                        .desired_width(320.0)
                        .hint_text(i18n.t("settings.audio.source_hint")),
                );
                ui.end_row();

                ui.label(i18n.t("settings.audio.mic_source"));
                ui.add_enabled(
                    enabled,
                    egui::TextEdit::singleline(&mut self.model.draft.audio.mic_source)
                        .desired_width(320.0)
                        .hint_text(i18n.t("settings.audio.source_hint")),
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::Volumes);
                ui.label(i18n.t("settings.audio.vrchat_volume"));
                ui.add_enabled(
                    enabled,
                    egui::Slider::new(&mut self.model.draft.audio.vrchat_volume_db, -60.0..=12.0)
                        .suffix(" dB")
                        .fixed_decimals(1),
                );
                ui.end_row();

                ui.label(i18n.t("settings.audio.mic_volume"));
                ui.add_enabled(
                    enabled,
                    egui::Slider::new(&mut self.model.draft.audio.mic_volume_db, -60.0..=12.0)
                        .suffix(" dB")
                        .fixed_decimals(1),
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::TrackLayout);
                ui.label(i18n.t("settings.audio.track_layout"));
                combo(
                    ui,
                    "settings_track_layout",
                    enabled,
                    &mut self.model.draft.audio.track_layout,
                    &[
                        (TrackLayout::One, i18n.t("settings.audio.track_layout.one")),
                        (TrackLayout::Two, i18n.t("settings.audio.track_layout.two")),
                        (
                            TrackLayout::Three,
                            i18n.t("settings.audio.track_layout.three"),
                        ),
                    ],
                );
                ui.end_row();
            });
    }

    fn osc_tab(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        egui::Grid::new("settings_osc_grid")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                let enabled = self.field_enabled(Field::OscEnabled);
                ui.label(i18n.t("settings.osc.enabled"));
                ui.add_enabled(
                    enabled,
                    egui::Checkbox::without_text(&mut self.model.draft.osc.enabled),
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::OscPorts);
                ui.label(i18n.t("settings.osc.receive_port"));
                ui.add_enabled(
                    enabled,
                    egui::DragValue::new(&mut self.model.draft.osc.vrchat_input_port)
                        .range(1..=65535)
                        .speed(1),
                );
                ui.end_row();

                ui.label(i18n.t("settings.osc.send_port"));
                ui.add_enabled(
                    enabled,
                    egui::DragValue::new(&mut self.model.draft.osc.listen_port)
                        .range(1..=65535)
                        .speed(1),
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::OscParams);
                for (label, value) in [
                    (
                        "settings.osc.record_param",
                        &mut self.model.draft.osc.record_param,
                    ),
                    (
                        "settings.osc.mic_param",
                        &mut self.model.draft.osc.mic_param,
                    ),
                    (
                        "settings.osc.vrchat_audio_param",
                        &mut self.model.draft.osc.vrchat_audio_param,
                    ),
                    (
                        "settings.osc.vrchat_audio_source_param",
                        &mut self.model.draft.osc.vrchat_audio_source_param,
                    ),
                    (
                        "settings.osc.immediate_mode_param",
                        &mut self.model.draft.osc.immediate_mode_param,
                    ),
                ] {
                    ui.label(i18n.t(label));
                    ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(value).desired_width(320.0),
                    );
                    ui.end_row();
                }
            });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(i18n.t("settings.osc.note"))
                .weak()
                .small(),
        );
    }

    fn system_tab(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let connected = self.model.is_connected();
        egui::Grid::new("settings_system_grid")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                let enabled = self.field_enabled(Field::DiskThreshold);
                ui.label(i18n.t("settings.system.disk_threshold"));
                ui.add_enabled(
                    enabled,
                    egui::DragValue::new(&mut self.model.draft.system.disk_threshold_gb)
                        .range(1..=1000)
                        .speed(1)
                        .suffix(" GB"),
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::Autostart);
                ui.label(i18n.t("settings.system.autostart"));
                ui.add_enabled(
                    enabled,
                    egui::Checkbox::without_text(&mut self.model.draft.system.autostart),
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::AutoUpdate);
                ui.label(i18n.t("settings.system.auto_update"));
                ui.add_enabled(
                    enabled,
                    egui::Checkbox::without_text(&mut self.model.draft.system.auto_update),
                );
                ui.end_row();

                let enabled = self.field_enabled(Field::ImmediateMode);
                ui.label(i18n.t("settings.system.immediate_mode"));
                ui.add_enabled_ui(enabled, |ui| {
                    ui.checkbox(&mut self.model.draft.system.immediate_mode, "");
                });
                ui.end_row();

                ui.label("");
                ui.label(
                    egui::RichText::new(i18n.t("settings.system.immediate_mode_hint"))
                        .weak()
                        .small(),
                );
                ui.end_row();

                ui.label(i18n.t("settings.system.version"));
                ui.monospace(env!("CARGO_PKG_VERSION"));
                ui.end_row();

                ui.label(i18n.t("settings.diagnostics.update"));
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            connected,
                            egui::Button::new(i18n.t("settings.diagnostics.check_update")),
                        )
                        .clicked()
                    {
                        self.send(UiAction::CheckUpdate);
                    }
                    if let Some(version) = self.model.update.clone() {
                        ui.label(i18n.tf(
                            "settings.diagnostics.update_available",
                            &[("version", &version)],
                        ));
                        if ui
                            .add_enabled(
                                connected,
                                egui::Button::new(i18n.t("settings.diagnostics.apply_update")),
                            )
                            .clicked()
                        {
                            self.send(UiAction::ApplyUpdate);
                        }
                    }
                });
                ui.end_row();

                let enabled = self.field_enabled(Field::Language);
                let previous = self.model.draft.system.language;
                let mut language = previous;
                ui.label(i18n.t("settings.system.language"));
                combo(
                    ui,
                    "settings_language",
                    enabled,
                    &mut language,
                    &[
                        (Language::Auto, i18n.t("settings.system.language.auto")),
                        (Language::Ja, i18n.t("settings.system.language.ja")),
                        (Language::En, i18n.t("settings.system.language.en")),
                    ],
                );
                ui.end_row();

                if language != previous {
                    self.model.draft.system.language = language;
                    self.pending_language = Some(language);
                }
            });
    }

    fn diagnostics_tab(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let connected = self.model.is_connected();
        ui.label(egui::RichText::new(i18n.t("settings.diagnostics.resolved_path")).strong());
        egui::Grid::new("settings_diagnostics_grid")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.label(i18n.t("settings.diagnostics.state"));
                ui.label(
                    egui::RichText::new(i18n.t(&self.model.state_label))
                        .strong()
                        .color(state_color(&self.model.state_label)),
                );
                ui.end_row();

                if let Some(resolved) = &self.model.resolved_path {
                    ui.label(i18n.t("settings.diagnostics.video"));
                    ui.monospace(&resolved.video);
                    ui.end_row();

                    ui.label(i18n.t("settings.diagnostics.convert"));
                    ui.monospace(&resolved.convert);
                    ui.end_row();

                    ui.label(i18n.t("settings.diagnostics.encoder"));
                    ui.monospace(&resolved.encoder);
                    ui.end_row();

                    ui.label(i18n.t("settings.diagnostics.cpu_fallback"));
                    ui.label(yes_no(i18n, resolved.cpu_fallback));
                    ui.end_row();

                    ui.label(i18n.t("settings.diagnostics.zero_copy"));
                    ui.label(yes_no(i18n, resolved.zero_copy));
                    ui.end_row();
                }
            });

        if self.model.resolved_path.is_none() {
            ui.label(egui::RichText::new(i18n.t("settings.diagnostics.empty")).weak());
        }

        ui.add_space(8.0);
        ui.separator();
        let diagnostics = self.model.diagnostics.clone();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(i18n.t("settings.diagnostics.details")).strong());
            if ui.button(i18n.t("settings.diagnostics.copy")).clicked() {
                ui.ctx().copy_text(diagnostics.clone());
            }
        });

        let mut details = diagnostics;
        ui.add(
            egui::TextEdit::multiline(&mut details)
                .desired_rows(8)
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace)
                .interactive(false),
        );

        ui.add_space(8.0);
        ui.separator();
        ui.label(egui::RichText::new(i18n.t("settings.diagnostics.update")).strong());
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    connected,
                    egui::Button::new(i18n.t("settings.diagnostics.check_update")),
                )
                .clicked()
            {
                self.send(UiAction::CheckUpdate);
            }
            if let Some(version) = self.model.update.clone() {
                ui.label(i18n.tf(
                    "settings.diagnostics.update_available",
                    &[("version", &version)],
                ));
                if ui
                    .add_enabled(
                        connected,
                        egui::Button::new(i18n.t("settings.diagnostics.apply_update")),
                    )
                    .clicked()
                {
                    self.send(UiAction::ApplyUpdate);
                }
            }
        });
    }

    fn draw(&mut self, ctx: &egui::Context) {
        if self.deps.focus_requested.swap(false, Ordering::AcqRel) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }

        self.refresh_state();
        if self
            .deps
            .state
            .read()
            .map(|state| state.closing)
            .unwrap_or(false)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.model.validate();

        let i18n = self.deps.i18n.clone();
        let i18n = i18n.read().unwrap_or_else(|poisoned| poisoned.into_inner());

        self.header(ctx, &i18n);
        self.footer(ctx, &i18n);
        egui::CentralPanel::default().show(ctx, |ui| {
            self.central(ui, &i18n);
        });

        drop(i18n);

        if let Some(language) = self.pending_language.take() {
            let resolved = Language::resolve(language, sys_locale::get_locale().as_deref());
            self.deps
                .i18n
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .set_language(resolved);
            ctx.request_repaint();
        }

        // Snapshot changes are pushed by the shell, but polling keeps the
        // elapsed clock and state badge live without extra shell wiring.
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

impl eframe::App for SettingsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

/// Open the settings window from the GUI process's local state cache.
pub fn run_settings_window(deps: UiDeps) -> Result<(), eframe::Error> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([900.0, 700.0])
            .with_min_inner_size([760.0, 560.0])
            .with_title(WINDOW_TITLE),
        ..Default::default()
    };

    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(move |cc| Ok(Box::new(SettingsApp::new(cc, deps)))),
    )
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        NOTO_SANS_JP.to_owned(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../assets/fonts/NotoSansJP-VF.ttf"
        ))),
    );
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, NOTO_SANS_JP.to_owned());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push(NOTO_SANS_JP.to_owned());
    ctx.set_fonts(fonts);
}

fn tab_button(ui: &mut egui::Ui, current: &mut Tab, tab: Tab, label: &str) {
    if ui
        .selectable_label(*current == tab, egui::RichText::new(label).strong())
        .clicked()
    {
        *current = tab;
    }
}

fn combo<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    enabled: bool,
    value: &mut T,
    options: &[(T, &str)],
) {
    let selected = options
        .iter()
        .find(|(option, _)| option == value)
        .map(|(_, label)| *label)
        .unwrap_or_default();

    ui.add_enabled_ui(enabled, |ui| {
        egui::ComboBox::from_id_salt(id)
            .selected_text(selected)
            .width(220.0)
            .show_ui(ui, |ui| {
                for (option, label) in options {
                    ui.selectable_value(value, *option, *label);
                }
            });
    });
}

fn state_badge<'a>(state_label: &'a str, i18n: &'a I18n) -> (egui::Color32, &'a str) {
    (state_color(state_label), i18n.t(state_label))
}

fn state_color(state_label: &str) -> egui::Color32 {
    match state_label {
        "settings.state.recording" | "settings.state.immediate_recording" => theme::RECORDING,
        "settings.state.starting" | "settings.state.stopping" => theme::WARNING,
        "settings.state.error" | "settings.state.immediate_failed" => theme::ERROR,
        _ => theme::ACCENT,
    }
}

fn yes_no(i18n: &I18n, value: bool) -> &str {
    if value {
        i18n.t("settings.diagnostics.yes")
    } else {
        i18n.t("settings.diagnostics.no")
    }
}

fn format_elapsed(total_seconds: i64) -> String {
    let seconds = total_seconds.max(0);
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex, RwLock};

    use chrono::Local;
    use crossbeam_channel::unbounded;
    use eframe::egui;
    use vrc_core::config::{Config, Fps, Language};
    use vrc_core::i18n::I18n;
    use vrc_core::plan::RecordingPlan;
    use vrc_core::state::{AppSnapshot, RecordingSession, ResolvedPath, State};

    use super::{SettingsApp, Tab, UiAction, UiDeps, format_elapsed, install_fonts};
    use crate::state::{ConnectionState, GuiState, SaveStatus};

    fn test_deps() -> (UiDeps, crossbeam_channel::Receiver<UiAction>) {
        let (actions, receiver) = unbounded();
        let state = Arc::new(RwLock::new(GuiState {
            snapshot: AppSnapshot {
                resolved: Some(ResolvedPath {
                    video: "pipewiresrc".into(),
                    convert: "vapostproc".into(),
                    encoder: "vah264enc".into(),
                    zero_copy: true,
                    cpu_fallback: false,
                }),
                pending_update: Some("0.2.0".into()),
                ..AppSnapshot::default()
            },
            config: Config::default(),
            config_revision: 0,
            connection: ConnectionState::Connected { daemon_pid: 1 },
            save_status: SaveStatus::Idle,
            operation_error: None,
            diagnostics_text: "settings diagnostics line".into(),
            closing: false,
        }));
        let deps = UiDeps {
            state,
            actions,
            i18n: Arc::new(RwLock::new(I18n::new(Language::En))),
            focus_requested: Arc::new(AtomicBool::new(false)),
            context: Arc::new(Mutex::new(None)),
        };
        (deps, receiver)
    }

    fn app_with_config_and_snapshot(
        ctx: &egui::Context,
        deps: UiDeps,
        config: Config,
        snapshot: AppSnapshot,
    ) -> SettingsApp {
        {
            let mut state = deps.state.write().unwrap();
            state.config = config;
            state.snapshot = snapshot;
        }
        SettingsApp::with_context(ctx, deps)
    }

    fn recording_snapshot() -> AppSnapshot {
        let config = Config::default();
        let plan = RecordingPlan::from_config(&config, Local::now(), Path::new("/tmp/vrc-ui-test"));
        AppSnapshot {
            state: State::Recording(RecordingSession {
                path: PathBuf::from("/tmp/vrc-ui-test/out.mp4"),
                started_at: Local::now(),
                plan,
                resolved: ResolvedPath {
                    video: "pipewiresrc".into(),
                    convert: "vapostproc".into(),
                    encoder: "vah264enc".into(),
                    zero_copy: true,
                    cpu_fallback: false,
                },
                split_index: 0,
            }),
            resolved: Some(ResolvedPath {
                video: "pipewiresrc".into(),
                convert: "vapostproc".into(),
                encoder: "vah264enc".into(),
                zero_copy: true,
                cpu_fallback: false,
            }),
            ..AppSnapshot::default()
        }
    }

    #[test]
    fn elapsed_time_is_zero_padded_hours_minutes_seconds() {
        assert_eq!(format_elapsed(0), "00:00:00");
        assert_eq!(format_elapsed(59), "00:00:59");
        assert_eq!(format_elapsed(61), "00:01:01");
        assert_eq!(format_elapsed(3_661), "01:01:01");
        assert_eq!(format_elapsed(-5), "00:00:00");
    }

    #[test]
    fn embedded_japanese_font_lays_out_text_headlessly() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label("VRC Stream Recorder 設定");
            });
        });
        assert!(!output.shapes.is_empty());
        assert!(
            !output.textures_delta.set.is_empty(),
            "the embedded font atlas should be uploaded"
        );
    }

    #[test]
    fn close_button_emits_viewport_close_command() {
        let ctx = egui::Context::default();
        let (deps, actions) = test_deps();
        let mut app = SettingsApp::with_context(&ctx, deps);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0));

        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| app.draw(ctx),
        );

        let pos = egui::pos2(863.0, 677.0);
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                events: vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ctx| app.draw(ctx),
        );

        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(
            commands.contains(&egui::ViewportCommand::Close),
            "clicking Close must request the native window to close: {commands:?}"
        );
        assert!(matches!(actions.try_recv(), Ok(UiAction::Close)));
        assert!(
            actions.try_recv().is_err(),
            "Close must remain a local action with no extra controller action"
        );
    }

    #[test]
    fn every_tab_renders_headlessly_in_japanese() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        deps.i18n
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_language(Language::Ja);
        let mut config = Config::default();
        config.system.language = Language::Ja;
        let mut app = app_with_config_and_snapshot(&ctx, deps, config, AppSnapshot::default());

        for tab in [
            Tab::Output,
            Tab::Audio,
            Tab::Osc,
            Tab::System,
            Tab::Diagnostics,
        ] {
            app.tab = tab;
            let output = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
            assert!(!output.shapes.is_empty(), "{tab:?} should paint");
        }
    }

    #[test]
    fn osc_audio_source_parameter_is_localized_and_rendered() {
        for language in [Language::En, Language::Ja] {
            let i18n = I18n::new(language);
            assert_ne!(
                i18n.t("settings.osc.vrchat_audio_source_param"),
                "settings.osc.vrchat_audio_source_param"
            );
        }

        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        let mut app = SettingsApp::with_context(&ctx, deps);
        assert_eq!(
            app.model.draft.osc.vrchat_audio_source_param,
            "VRCStreamCam_SystemAudio"
        );

        app.tab = Tab::Osc;
        let output = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
        assert!(!output.shapes.is_empty(), "the OSC tab should paint");
    }

    #[test]
    fn osc_immediate_mode_parameter_is_localized_and_rendered() {
        for language in [Language::En, Language::Ja] {
            let i18n = I18n::new(language);
            assert_ne!(
                i18n.t("settings.osc.immediate_mode_param"),
                "settings.osc.immediate_mode_param"
            );
        }

        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        let mut config = Config::default();
        config.osc.immediate_mode_param = "CustomImmediate".into();
        let mut app =
            app_with_config_and_snapshot(&ctx, deps, config.clone(), AppSnapshot::default());

        app.tab = Tab::Osc;
        let output = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
        assert!(!output.shapes.is_empty(), "the OSC tab should paint");
        assert_eq!(app.model.draft.osc.immediate_mode_param, "CustomImmediate");
        assert_eq!(app.model.draft, config);
    }

    #[test]
    fn immediate_mode_snapshot_renders_the_waiting_state_and_disables_manual_controls() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        let snapshot = AppSnapshot {
            immediate_mode: true,
            immediate_signal: false,
            ..AppSnapshot::default()
        };
        let mut app =
            app_with_config_and_snapshot(&ctx, deps, Config::default(), snapshot);

        assert!(app.model.immediate_mode);
        assert!(!app.model.immediate_signal);
        assert_eq!(app.model.state_label, "settings.state.immediate_waiting");
        assert!(!app.model.can_start());
        assert!(!app.model.can_stop());

        app.tab = Tab::System;
        let output = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
        assert!(!output.shapes.is_empty(), "the System tab should paint");
    }

    #[test]
    fn supplied_non_default_config_survives_window_construction() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        let mut config = Config::default();
        config.output.fps = Fps::Fps30;
        config.output.dir = "/tmp/vrc-ui-custom-output".into();
        config.osc.listen_port = 9101;
        config.system.language = Language::Ja;
        deps.i18n
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_language(Language::Ja);

        let mut app =
            app_with_config_and_snapshot(&ctx, deps, config.clone(), AppSnapshot::default());
        assert_eq!(app.model.draft, config);
        assert_eq!(
            app.deps
                .i18n
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .language(),
            Language::Ja,
            "the shared i18n language must not be overwritten by rendering"
        );

        let _ = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
        assert_eq!(
            app.model.draft, config,
            "rendering must not replace the supplied configuration"
        );
    }

    #[test]
    fn default_construction_preserves_the_shells_i18n() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        deps.i18n
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_language(Language::Ja);

        let app = SettingsApp::with_context(&ctx, deps);

        assert_eq!(app.model.draft, Config::default());
        assert_eq!(
            app.deps
                .i18n
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .language(),
            Language::Ja,
            "construction must not overwrite the shared language"
        );
    }

    #[test]
    fn diagnostics_text_is_loaded_into_the_model() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        let mut app = SettingsApp::with_context(&ctx, deps);

        app.tab = Tab::Diagnostics;
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));

        assert!(
            app.model.diagnostics.contains("settings diagnostics line"),
            "{}",
            app.model.diagnostics
        );
    }

    #[test]
    fn pending_language_switch_updates_i18n() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        let mut config = Config::default();
        config.system.language = Language::En;
        let mut app = app_with_config_and_snapshot(&ctx, deps, config, AppSnapshot::default());

        app.pending_language = Some(Language::Ja);
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));

        assert_eq!(
            app.deps
                .i18n
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .language(),
            Language::Ja
        );
    }

    #[test]
    fn recording_state_renders_output_and_audio_with_elapsed_header() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        let mut app = app_with_config_and_snapshot(
            &ctx,
            deps,
            Config::default(),
            recording_snapshot(),
        );

        for tab in [Tab::Output, Tab::Audio] {
            app.tab = tab;
            let output = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
            assert!(!output.shapes.is_empty(), "{tab:?} should paint");
        }

        assert!(app.model.recording);
        assert!(app.model.started_at.is_some());
    }

    #[test]
    fn disconnected_and_save_banners_render_and_close_still_works() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        {
            let mut state = deps.state.write().unwrap();
            state.connection = ConnectionState::Disconnected {
                reason: "daemon not running".into(),
            };
            state.save_status = SaveStatus::Failed {
                message: "disk full".into(),
            };
        }
        let mut app = SettingsApp::with_context(&ctx, deps);
        let output = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
        assert!(!output.shapes.is_empty());
        assert!(!app.model.can_start());
        assert!(!app.model.can_save());
        assert_eq!(app.model.save_error.as_deref(), Some("disk full"));
    }

    #[test]
    fn focus_request_restores_and_focuses_window() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        deps.focus_requested.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut app = SettingsApp::with_context(&ctx, deps);
        let output = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(commands.contains(&egui::ViewportCommand::Minimized(false)));
        assert!(commands.contains(&egui::ViewportCommand::Visible(true)));
        assert!(commands.contains(&egui::ViewportCommand::Focus));
    }

    #[test]
    fn closing_state_requests_window_close() {
        let ctx = egui::Context::default();
        let (deps, _actions) = test_deps();
        deps.state.write().unwrap().closing = true;
        let mut app = SettingsApp::with_context(&ctx, deps);
        let output = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(commands.contains(&egui::ViewportCommand::Close));
    }

    #[test]
    fn connection_and_save_banner_locale_keys_exist() {
        for language in [Language::En, Language::Ja] {
            let i18n = I18n::new(language);
            for key in [
                "settings.connection.connecting",
                "settings.connection.disconnected",
                "settings.connection.reconnect",
                "settings.save.pending",
                "settings.save.failed",
                "settings.operation.failed",
            ] {
                assert_ne!(i18n.t(key), key, "{key} is missing for {language:?}");
            }
        }
    }
}
