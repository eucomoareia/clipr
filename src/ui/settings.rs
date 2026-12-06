//! Paineis "Gravacao" e "Configuracoes" do overlay.

use super::icon::{self, Ph};
use super::theme;
use super::widgets::{self, combo, group, row, slider, toggle, FIELD_W};
use super::{App, Confirm, KeyField, Status};
use crate::config::{CODECS, QUALITIES};
use crate::monitors::Monitor;
use crate::{feedback, keys, util};
use egui::{Color32, RichText};

const FPS_CHOICES: [u32; 7] = [30, 60, 90, 120, 144, 165, 240];

/// Medidor de nivel: as mesmas cores dos medidores do Echo.
const METER_OK: Color32 = Color32::from_rgb(80, 200, 110);
const METER_HOT: Color32 = Color32::from_rgb(235, 200, 70);
const METER_CLIP: Color32 = Color32::from_rgb(235, 60, 50);

/// Medidor de nivel (pico em 0..1, escala de -60 a 0 dB), como os do Echo.
pub(super) fn meter(ui: &mut egui::Ui, level: f32, enabled: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(6.0, 22.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, widgets::CONTROL);
    if !enabled {
        return;
    }
    let db = 20.0 * level.max(1e-5).log10();
    let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    if frac > 0.0 {
        let color = if db > -1.0 {
            METER_CLIP
        } else if db > -9.0 {
            METER_HOT
        } else {
            METER_OK
        };
        let mut fill = rect;
        fill.set_top(rect.bottom() - rect.height() * frac);
        p.rect_filled(fill, 3.0, color);
    }
}

fn monitor_label(list: &[Monitor], name: &str) -> String {
    match list.iter().find(|m| m.name == name) {
        Some(m) if !m.label.is_empty() => {
            format!("{} · {} · {}×{}", m.label, m.name, m.width, m.height)
        }
        Some(m) if m.width > 0 => format!("{} · {}×{}", m.name, m.width, m.height),
        Some(m) => m.name.clone(),
        None => format!("{name} (disconnected)"),
    }
}

impl App {
    /// As opcoes da gravacao (ligar e desligar ficam ao lado da logo).
    pub(super) fn replay_panel(&mut self, ui: &mut egui::Ui, st: &Status) {
        group(ui, "Video", |ui| self.recording_rows(ui));
        group(ui, "Clip audio", |ui| self.clip_audio_rows(ui, st));
        group(ui, "Files", |ui| self.file_rows(ui));
    }

    fn recording_rows(&mut self, ui: &mut egui::Ui) {
        row(ui, "Length", |ui| {
            slider(ui, &mut self.cfg.seconds, 10, 600, " s", 150.0);
        });
        row(ui, "FPS", |ui| {
            combo("fps", FIELD_W, self.cfg.fps.to_string()).show_ui(ui, |ui| {
                for f in FPS_CHOICES {
                    ui.selectable_value(&mut self.cfg.fps, f, f.to_string());
                }
            });
        });
        row(ui, "Quality", |ui| {
            combo("qualidade", FIELD_W, self.cfg.quality_label()).show_ui(ui, |ui| {
                for (v, label) in QUALITIES {
                    ui.selectable_value(&mut self.cfg.quality, v.to_string(), label);
                }
            });
        });
        row(ui, "Codec", |ui| {
            let current = CODECS
                .iter()
                .find(|c| c.0 == self.cfg.codec)
                .map(|c| c.1)
                .unwrap_or_default();
            combo("codec", FIELD_W, current).show_ui(ui, |ui| {
                for (v, name) in CODECS {
                    ui.selectable_value(&mut self.cfg.codec, v.to_string(), name);
                }
            });
        });
        row(ui, "Monitor", |ui| {
            let auto = self
                .monitors
                .first()
                .map(|m| format!("Automatic ({})", m.name))
                .unwrap_or_else(|| "Automatic".into());
            let selected = if self.cfg.monitor.is_empty() {
                auto.clone()
            } else {
                monitor_label(&self.monitors, &self.cfg.monitor)
            };
            ui.scope(|ui| {
                ui.set_max_width(FIELD_W);
                combo("monitor", FIELD_W, selected).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.cfg.monitor, String::new(), auto);
                    for m in &self.monitors {
                        ui.selectable_value(
                            &mut self.cfg.monitor,
                            m.name.clone(),
                            monitor_label(&self.monitors, &m.name),
                        );
                    }
                });
            });
        });
        row(ui, "Show cursor", |ui| {
            toggle(ui, &mut self.cfg.cursor);
        });
    }

    fn file_rows(&mut self, ui: &mut egui::Ui) {
        let mut open = false;
        row(ui, "Folder", |ui| {
            open = icon::button(ui, Ph::FolderOpen, 16.0, "Open folder").clicked();
            ui.add(
                egui::TextEdit::singleline(&mut self.dir_text)
                    .desired_width(ui.available_width().min(FIELD_W + 30.0))
                    .margin(egui::vec2(10.0, 6.0)),
            );
        });
        if open {
            self.open_dir();
        }
    }

    fn clip_audio_rows(&mut self, ui: &mut egui::Ui, st: &Status) {
        for (label, on, volume, level) in [
            (
                "Computer",
                &mut self.cfg.system_audio,
                &mut self.cfg.system_volume,
                st.level("level_system"),
            ),
            (
                "Microphone",
                &mut self.cfg.mic,
                &mut self.cfg.mic_volume,
                st.level("level_mic"),
            ),
        ] {
            let enabled = *on;
            row(ui, label, |ui| {
                meter(ui, level, enabled);
                ui.add_enabled_ui(enabled, |ui| slider(ui, volume, 0, 200, " %", 110.0));
                toggle(ui, on);
            });
        }
        let both = self.cfg.system_audio && self.cfg.mic;
        row(ui, "Microphone on a separate track", |ui| {
            ui.add_enabled_ui(both, |ui| toggle(ui, &mut self.cfg.separate_tracks));
        });
    }

    /// Atalhos, avisos e o "desligar tudo".
    pub(super) fn settings_panel(&mut self, ui: &mut egui::Ui) {
        group(ui, "Shortcuts", |ui| {
            for (field, label) in [
                (KeyField::Clip, "Save clip"),
                (KeyField::Print, "Screenshot"),
                (KeyField::Overlay, "Open overlay"),
            ] {
                let mut clear = false;
                row(ui, label, |ui| {
                    let value = self.key_mut(field).clone();
                    let capturing = self.capturing == Some(field);
                    ui.add_enabled_ui(!value.is_empty() && !capturing, |ui| {
                        clear = icon::button(ui, Ph::X, 14.0, "Clear shortcut").clicked();
                    });
                    let text = if capturing {
                        RichText::new("Press the keys…").color(theme::ACCENT)
                    } else if value.is_empty() {
                        RichText::new("None").color(theme::TEXT_DIM)
                    } else {
                        RichText::new(keys::pretty(&value))
                            .monospace()
                            .color(Color32::WHITE)
                    };
                    if widgets::keycap(ui, text, capturing, 150.0).clicked() {
                        self.capturing = if capturing { None } else { Some(field) };
                    }
                });
                if clear {
                    self.key_mut(field).clear();
                    self.capturing = None;
                }
            }
        });

        group(ui, "On save", |ui| {
            row(ui, "Notification", |ui| {
                toggle(ui, &mut self.cfg.notify);
            });
            row(ui, "Sound", |ui| {
                toggle(ui, &mut self.cfg.sound);
            });
            let mut test = false;
            row(ui, "Test", |ui| {
                test = icon::text_button(ui, Ph::Bell, "Show", false).clicked();
            });
            if test {
                let cfg = self.cfg.clone();
                let dir = util::expand_tilde(self.dir_text.trim());
                std::thread::spawn(move || {
                    if cfg.sound {
                        feedback::play_sound();
                    }
                    if cfg.notify {
                        feedback::notify_file(
                            "Clip saved",
                            &dir.join("Replay_example.mp4"),
                            "video-x-generic",
                        );
                    }
                });
            }
        });

        group(ui, "System", |ui| {
            row(ui, "Start replay when the computer starts", |ui| {
                toggle(ui, &mut self.cfg.autostart);
            });
            row(ui, "Turn off replay and shortcuts", |ui| {
                if ui
                    .add_enabled_ui(!self.busy, |ui| {
                        icon::text_button(ui, Ph::Power, "Turn off all…", false)
                    })
                    .inner
                    .clicked()
                {
                    self.confirm = Some(Confirm::Uninstall);
                }
            });
        });
    }
}
