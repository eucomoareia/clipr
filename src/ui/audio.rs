//! Painel "Audio" do overlay, como o mixer do Win+G: saida, microfone e o
//! volume de cada app que esta tocando som.

use super::icon::{self, Ph};
use super::theme;
use super::widgets;
use super::{load_png, ERROR};
use crate::mixer::{self, Cmd, Snapshot};
use crate::util;
use egui::{vec2, Color32, Rect, RichText, Stroke};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Por quanto tempo o valor mexido aqui vale mais que o lido do sistema (o
/// `pactl` leva um instante para aplicar; sem isso o slider "pula de volta").
const HOLD: Duration = Duration::from_millis(1500);
const ICON: f32 = 26.0;
const ROW_H: f32 = 28.0;
/// Coluna do aparelho e do nome do app: os volumes ficam alinhados.
const NAME_W: f32 = 150.0;

pub struct Mixer {
    snap: Arc<Mutex<Option<Result<Snapshot, String>>>>,
    tx: Sender<Cmd>,
    /// Valor que a pessoa acabou de mexer, ainda nao confirmado pelo sistema.
    local: HashMap<String, (u32, Instant)>,
    icons: HashMap<String, Option<egui::TextureHandle>>,
}

impl Mixer {
    /// Uma thread aplica os comandos (so o ultimo de cada alvo) e rele o
    /// estado do som a cada 0,7 s.
    pub fn start(ctx: &egui::Context) -> Self {
        let snap = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel::<Cmd>();
        let (shared, ctx) = (snap.clone(), ctx.clone());
        std::thread::spawn(move || loop {
            // A primeira leitura sai na hora; depois, a cada 0,7 s ou logo
            // apos um comando.
            let first_read = shared.lock().unwrap().is_none();
            let wait = if first_read {
                Duration::ZERO
            } else {
                Duration::from_millis(700)
            };
            match rx.recv_timeout(wait) {
                Ok(first) => {
                    let mut last: Vec<Cmd> = Vec::new();
                    for c in std::iter::once(first).chain(rx.try_iter()) {
                        last.retain(|x| x.key() != c.key());
                        last.push(c);
                    }
                    for c in last {
                        if let Err(e) = c.run() {
                            eprintln!("error: {e}");
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            *shared.lock().unwrap() = Some(mixer::snapshot());
            ctx.request_repaint();
        });
        Self {
            snap,
            tx,
            local: HashMap::new(),
            icons: HashMap::new(),
        }
    }

    fn send(&mut self, key: String, value: u32, cmd: Cmd) {
        self.local.insert(key, (value, Instant::now()));
        let _ = self.tx.send(cmd);
    }

    fn shown(&self, key: &str, real: u32) -> u32 {
        match self.local.get(key) {
            Some((v, t)) if t.elapsed() < HOLD => *v,
            _ => real,
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let snap = self.snap.lock().unwrap().clone();
        let s = match snap {
            None => {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(theme::PAD + 4.0);
                    ui.spinner();
                });
                return;
            }
            Some(Err(e)) => {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(theme::PAD + 4.0);
                    ui.add(
                        egui::Label::new(RichText::new(format!("Error: {e}")).color(ERROR)).wrap(),
                    );
                });
                return;
            }
            Some(Ok(s)) => s,
        };

        super::group(ui, "", |ui| {
            self.device_row(ui, &s, true);
            self.device_row(ui, &s, false);
        });
        super::group(ui, "Apps", |ui| {
            if s.apps.is_empty() {
                pad(ui, |ui| {
                    ui.label(RichText::new("No apps playing").color(theme::TEXT_DIM));
                });
            }
            for app in &s.apps {
                let tex = self.icon(ui.ctx(), &app.icon);
                let (vk, mk) = (format!("av {}", app.key), format!("am {}", app.key));
                let muted = self.shown(&mk, app.mute as u32) == 1;
                let mut v = self.shown(&vk, app.volume);
                pad(ui, |ui| {
                    if mute_toggle(ui, muted, |p, r| {
                        paint_app_icon(p, r, tex.as_ref(), &app.name)
                    }) {
                        let m = !muted;
                        self.send(mk.clone(), m as u32, Cmd::AppMute(app.ids.clone(), m));
                    }
                    ui.allocate_ui_with_layout(
                        vec2(NAME_W, ROW_H),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.set_min_width(NAME_W);
                            ui.add(
                                egui::Label::new(RichText::new(&app.name).color(Color32::WHITE))
                                    .truncate(),
                            );
                        },
                    );
                    if volume_slider(ui, &mut v) {
                        self.send(vk.clone(), v, Cmd::AppVolume(app.ids.clone(), v));
                    }
                });
            }
        });
    }

    /// Uma linha: mudo (o icone), aparelho e volume, da saida (`output`) ou
    /// do microfone.
    fn device_row(&mut self, ui: &mut egui::Ui, s: &Snapshot, output: bool) {
        let (list, current, glyph) = if output {
            (&s.sinks, s.sink(), Ph::SpeakerHigh)
        } else {
            (&s.sources, s.source(), Ph::Microphone)
        };
        let Some(dev) = current.cloned() else {
            pad(ui, |ui| {
                ui.label(RichText::new("None").color(theme::TEXT_DIM));
            });
            return;
        };
        let tag = if output { "s" } else { "o" };
        let (vk, mk) = (
            format!("{tag}v {}", dev.name),
            format!("{tag}m {}", dev.name),
        );
        let muted = self.shown(&mk, dev.mute as u32) == 1;
        let mut v = self.shown(&vk, dev.volume);
        pad(ui, |ui| {
            if mute_toggle(ui, muted, |p, r| {
                icon::paint(p, r.shrink(4.0), glyph, false, theme::TEXT)
            }) {
                let m = !muted;
                let cmd = if output {
                    Cmd::SinkMute(dev.name.clone(), m)
                } else {
                    Cmd::SourceMute(dev.name.clone(), m)
                };
                self.send(mk.clone(), m as u32, cmd);
            }
            let mut chosen = None;
            ui.allocate_ui_with_layout(
                vec2(NAME_W, ROW_H),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(NAME_W);
                    widgets::combo(if output { "saida" } else { "entrada" }, NAME_W, &dev.label)
                        .show_ui(ui, |ui| {
                            for d in list {
                                if ui.selectable_label(d.name == dev.name, &d.label).clicked() {
                                    chosen = Some(d.name.clone());
                                }
                            }
                        });
                },
            );
            if let Some(name) = chosen {
                let cmd = if output {
                    Cmd::DefaultSink(name)
                } else {
                    Cmd::DefaultSource(name)
                };
                let _ = self.tx.send(cmd);
            }
            if volume_slider(ui, &mut v) {
                let cmd = if output {
                    Cmd::SinkVolume(dev.name.clone(), v)
                } else {
                    Cmd::SourceVolume(dev.name.clone(), v)
                };
                self.send(vk.clone(), v, cmd);
            }
        });
    }

    fn icon(&mut self, ctx: &egui::Context, name: &str) -> Option<egui::TextureHandle> {
        self.icons
            .entry(name.to_string())
            .or_insert_with(|| {
                let img = icon_path(name).and_then(|p| load_png(&p, 48))?;
                Some(ctx.load_texture(format!("app-{name}"), img, egui::TextureOptions::LINEAR))
            })
            .clone()
    }
}

/// Linha do mixer: altura fixa, com a margem dos grupos e uma linha fina
/// entre uma e outra.
fn pad(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let full = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), widgets::ROW_H));
    if full.top() > ui.max_rect().top() + 2.0 {
        ui.painter().hline(
            (full.left() + 14.0)..=(full.right() - 14.0),
            full.top(),
            Stroke::new(1.0, Color32::from_white_alpha(8)),
        );
    }
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(full.shrink2(vec2(12.0, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            add(ui)
        },
    );
    ui.advance_cursor_after_rect(full);
}

/// Icone do app, ou a inicial do nome num quadrado se o tema nao tiver.
fn paint_app_icon(p: &egui::Painter, r: Rect, tex: Option<&egui::TextureHandle>, name: &str) {
    let r = r.shrink(2.0);
    match tex {
        Some(t) => {
            p.image(
                t.id(),
                r,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            p.rect_filled(r, 4.0, theme::BAR_LIGHT);
            let letter: String = name
                .chars()
                .next()
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_default();
            p.text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                letter,
                theme::text(12.0),
                Color32::WHITE,
            );
        }
    }
}

/// O icone da linha e o botao de mudo: riscado em vermelho quando esta mudo.
fn mute_toggle(ui: &mut egui::Ui, muted: bool, paint: impl FnOnce(&egui::Painter, Rect)) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ICON, ICON), egui::Sense::click());
    let resp = resp.on_hover_text(if muted { "Unmute" } else { "Mute" });
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Mute"));
    if resp.hovered() {
        ui.painter().rect_filled(r, 8.0, widgets::CONTROL_HOVER);
    }
    paint(ui.painter(), r);
    if muted {
        ui.painter()
            .rect_filled(r, 8.0, Color32::from_black_alpha(110));
        let k = r.shrink(4.0);
        ui.painter()
            .line_segment([k.left_top(), k.right_bottom()], Stroke::new(2.0, ERROR));
    }
    resp.clicked()
}

/// Volume de 0 a 100 % (ate 150 % se ja estiver acima de 100).
fn volume_slider(ui: &mut egui::Ui, v: &mut u32) -> bool {
    let max = if *v > 100 { 150 } else { 100 };
    let w = (ui.available_width() - 60.0 - 4.0).clamp(60.0, 260.0);
    widgets::slider(ui, v, 0, max, " %", w).changed()
}

/// Onde o tema de icones guarda o PNG do app (`google-chrome` ->
/// `/usr/share/icons/hicolor/48x48/apps/google-chrome.png`).
fn icon_path(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let home = util::home();
    let bases = [
        home.join(".local/share/icons/hicolor"),
        PathBuf::from("/usr/share/icons/hicolor"),
        PathBuf::from("/var/lib/flatpak/exports/share/icons/hicolor"),
        home.join(".local/share/flatpak/exports/share/icons/hicolor"),
    ];
    let names = [name.to_string(), name.to_lowercase()];
    for size in ["48x48", "64x64", "128x128", "256x256", "32x32"] {
        for base in &bases {
            for n in &names {
                let p = base.join(size).join("apps").join(format!("{n}.png"));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    names
        .iter()
        .map(|n| PathBuf::from("/usr/share/pixmaps").join(format!("{n}.png")))
        .find(|p| p.is_file())
}
