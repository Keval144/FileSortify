//! `eframe`/`egui` renderer for `filesortify-gui`.

use eframe::egui::{self, Color32, RichText, TextureHandle, TextureOptions};
use filesortify_core::duration::format_duration;
use filesortify_core::fs_real::{RealClock, StdFsAdapter};

use crate::app::{GuiState, Tab};
use crate::icon::header_color_image;

/// `eframe` application wrapper around [`GuiState`].
pub struct FileSortifyGuiApp {
    state: GuiState,
    icon_texture: Option<TextureHandle>,
    fs: StdFsAdapter,
    clock: RealClock,
}

impl FileSortifyGuiApp {
    /// Construct the GUI application and perform an initial preview refresh.
    pub fn new(cc: &eframe::CreationContext<'_>, mut state: GuiState) -> Self {
        let icon_texture = header_color_image().map(|img| {
            cc.egui_ctx
                .load_texture("filesortify-icon", img, TextureOptions::LINEAR)
        });
        let fs = StdFsAdapter;
        let clock = RealClock;
        state.refresh(&fs, &clock);
        Self {
            state,
            icon_texture,
            fs,
            clock,
        }
    }
}

impl eframe::App for FileSortifyGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if let Some(tex) = &self.icon_texture {
                    ui.image((tex.id(), egui::vec2(28.0, 28.0)));
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new("FileSortify").strong().size(18.0));
                    ui.label(
                        RichText::new(format!(
                            "Calm organizer · {} interval · {} quiet period",
                            format_duration(self.state.config.general.interval),
                            format_duration(self.state.config.general.min_age)
                        ))
                        .small()
                        .weak(),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        self.state.refresh(&self.fs, &self.clock);
                    }
                    ui.checkbox(&mut self.state.dry_run, "Dry-run");
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.state.tab, Tab::Preview, "Preview");
                ui.selectable_value(&mut self.state.tab, Tab::Rules, "Rules");
                ui.selectable_value(&mut self.state.tab, Tab::Undo, "Undo");
                ui.selectable_value(&mut self.state.tab, Tab::Status, "Status");
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(&self.state.status_message);
                if self.state.rules_dirty {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new("Unsaved rule changes")
                                .color(Color32::from_rgb(220, 160, 40)),
                        );
                    });
                }
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.state.tab {
            Tab::Preview => self.render_preview(ui),
            Tab::Rules => self.render_rules(ui),
            Tab::Undo => self.render_undo(ui),
            Tab::Status => self.render_status(ui),
        });
    }
}

impl FileSortifyGuiApp {
    fn render_preview(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Min age:");
            ui.add(egui::TextEdit::singleline(&mut self.state.min_age_input).desired_width(64.0));
            let label = if self.state.dry_run {
                "Preview Sort"
            } else {
                "Sort Now"
            };
            if ui.button(label).clicked() {
                self.state.sort_now(&self.fs, &self.clock);
            }
            ui.separator();
            ui.label(format!(
                "{} eligible · {} deferred/ignored",
                self.state.eligible_count, self.state.skipped_count
            ));
        });
        ui.separator();

        if self.state.preview_rows.is_empty() {
            ui.label("Nothing to sort in watched directories right now.");
            return;
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            egui::Grid::new("preview_grid")
                .striped(true)
                .num_columns(3)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    ui.strong("Status");
                    ui.strong("File");
                    ui.strong("Destination / Reason");
                    ui.end_row();
                    for row in &self.state.preview_rows {
                        if row.will_move {
                            ui.label(RichText::new("Move").color(Color32::from_rgb(76, 175, 80)));
                        } else {
                            ui.label(RichText::new("Skip").weak());
                        }
                        ui.label(&row.name);
                        ui.label(&row.detail);
                        ui.end_row();
                    }
                });
        });
    }

    fn render_rules(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Filter:");
            if ui
                .add(egui::TextEdit::singleline(&mut self.state.rule_filter).desired_width(180.0))
                .changed()
            {
                self.state.rebuild_filtered_rules();
            }
            ui.separator();
            ui.label(format!(
                "{} / {} rules",
                self.state.filtered_rules.len(),
                self.state.config.rules.len()
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Save config.toml").clicked() {
                    self.state.save_config();
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("Ext:");
            ui.add(
                egui::TextEdit::singleline(&mut self.state.rule_ext_input)
                    .hint_text("webp")
                    .desired_width(80.0),
            );
            ui.label("Category:");
            ui.add(
                egui::TextEdit::singleline(&mut self.state.rule_cat_input)
                    .hint_text("Images/Photos")
                    .desired_width(200.0),
            );
            if ui.button("Add / Update").clicked() {
                self.state.upsert_rule();
            }
        });
        ui.separator();

        let mut to_delete: Option<String> = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            egui::Grid::new("rules_grid")
                .striped(true)
                .num_columns(3)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    ui.strong("Extension");
                    ui.strong("Category");
                    ui.strong("Action");
                    ui.end_row();
                    for (ext, cat) in &self.state.filtered_rules {
                        ui.monospace(ext);
                        ui.label(cat);
                        if ui.small_button("Delete").clicked() {
                            to_delete = Some(ext.clone());
                        }
                        ui.end_row();
                    }
                });
        });
        if let Some(ext) = to_delete {
            self.state.delete_rule(&ext);
        }
    }

    fn render_undo(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let label = if self.state.dry_run {
                "Preview Undo"
            } else {
                "Undo Selected Batch"
            };
            if ui
                .add_enabled(
                    self.state.selected_batch.is_some(),
                    egui::Button::new(label),
                )
                .clicked()
            {
                self.state.undo_selected(&self.fs, &self.clock);
            }
            ui.label(format!("{} batch(es) in journal", self.state.batches.len()));
        });
        ui.separator();

        if self.state.batches.is_empty() {
            ui.label("No undo batches recorded yet.");
            return;
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            for (idx, batch) in self.state.batches.iter().enumerate() {
                let selected = self.state.selected_batch == Some(idx);
                let text = format!("{}  ({} file(s))", batch.batch_id, batch.entries.len());
                if ui.selectable_label(selected, text).clicked() {
                    self.state.selected_batch = Some(idx);
                }
            }
        });
    }

    fn render_status(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("status_grid")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.strong("Config file");
                ui.monospace(self.state.config_path.display().to_string());
                ui.end_row();

                ui.strong("Journal file");
                ui.monospace(self.state.journal_path.display().to_string());
                ui.end_row();

                ui.strong("Watch mode");
                ui.label(format!("{:?}", self.state.config.general.mode));
                ui.end_row();

                ui.strong("Sweep interval");
                ui.label(format_duration(self.state.config.general.interval));
                ui.end_row();

                ui.strong("Quiet period (min_age)");
                ui.label(format_duration(self.state.config.general.min_age));
                ui.end_row();

                ui.strong("Fallback folder");
                ui.label(&self.state.config.general.fallback_dir);
                ui.end_row();

                ui.strong("Rules");
                ui.label(format!(
                    "{} extensions across {} categories",
                    self.state.config.rules.len(),
                    self.state.category_count()
                ));
                ui.end_row();
            });

        ui.add_space(10.0);
        if ui.button("Open config.toml").clicked() {
            self.state.open_config();
        }
        ui.separator();
        ui.strong("Watched directories:");
        for root in self.state.watch_roots() {
            ui.monospace(root.display().to_string());
        }
    }
}
