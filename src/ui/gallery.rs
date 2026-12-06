//! Painel "Galeria" do overlay: os ultimos clipes e prints.

use super::icon::{self, Ph};
use super::theme;
use super::{load_png, player};
use crate::util;
use egui::{pos2, vec2, Color32, Rect, RichText};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::SystemTime;

const MAX_ITEMS: usize = 40;
const THUMB: egui::Vec2 = egui::Vec2::new(96.0, 54.0);
const ROW_H: f32 = 66.0;

pub struct Item {
    pub path: PathBuf,
    pub video: bool,
    pub modified: SystemTime,
}

/// O que um clique na galeria pede.
pub enum Event {
    None,
    /// Abriu a pasta fora: o overlay fecha.
    OpenedOutside,
    /// Mostrar no visualizador (`true` = clipe).
    Show(PathBuf, bool),
}

pub struct Gallery {
    items: Vec<Item>,
    ctx: egui::Context,
    thumbs: HashMap<PathBuf, egui::TextureHandle>,
    asked: HashSet<PathBuf>,
    tx: Sender<(PathBuf, Option<egui::ColorImage>)>,
    rx: Receiver<(PathBuf, Option<egui::ColorImage>)>,
}

/// Os clipes e prints do clipr numa pasta, os mais novos primeiro.
pub fn scan(dir: &Path) -> Vec<Item> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<Item> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let video = name.starts_with("Replay_") && name.ends_with(".mp4");
            let print = name.starts_with("Print_") && name.ends_with(".png");
            if !video && !print {
                return None;
            }
            let meta = e.metadata().ok()?;
            // Vazio: o nome reservado de um clipe que ainda esta sendo salvo.
            if meta.len() == 0 {
                return None;
            }
            Some(Item {
                path: e.path(),
                video,
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            })
        })
        .collect();
    items.sort_by_key(|i| std::cmp::Reverse(i.modified));
    items.truncate(MAX_ITEMS);
    items
}

impl Gallery {
    pub fn new(ctx: &egui::Context, dir: &Path) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            items: scan(dir),
            ctx: ctx.clone(),
            thumbs: HashMap::new(),
            asked: HashSet::new(),
            tx,
            rx,
        }
    }

    pub fn rescan(&mut self, dir: &Path) {
        self.items = scan(dir);
    }

    /// O item mais novo (para o visualizador abrir com algo).
    pub fn newest(&self) -> Option<(PathBuf, bool)> {
        self.items.first().map(|i| (i.path.clone(), i.video))
    }

    /// Miniatura (o print reduzido ou o primeiro quadro do clipe), lida numa
    /// thread.
    fn thumb(&mut self, path: &Path, video: bool) -> Option<egui::TextureHandle> {
        for (p, img) in self.rx.try_iter() {
            if let Some(img) = img {
                let tex = self.ctx.load_texture(
                    format!("thumb-{}", p.display()),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                self.thumbs.insert(p, tex);
            }
        }
        if let Some(t) = self.thumbs.get(path) {
            return Some(t.clone());
        }
        if self.asked.insert(path.to_path_buf()) {
            let (tx, ctx, path) = (self.tx.clone(), self.ctx.clone(), path.to_path_buf());
            std::thread::spawn(move || {
                let w = (THUMB.x * 2.0) as usize;
                let img = if video {
                    player::thumbnail(&path, w)
                } else {
                    load_png(&path, w)
                };
                let _ = tx.send((path, img));
                ctx.request_repaint();
            });
        }
        None
    }

    /// `selected` e o que esta no visualizador (fica marcado).
    pub fn ui(&mut self, ui: &mut egui::Ui, dir: &Path, selected: Option<&Path>) -> Event {
        let mut event = Event::None;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            let n = self.items.len();
            let count = match n {
                0 => "Nothing saved yet".to_string(),
                1 => "1 item".to_string(),
                _ if n >= MAX_ITEMS => format!("{n} most recent"),
                _ => format!("{n} items"),
            };
            ui.label(RichText::new(count).size(12.5).color(theme::TEXT_DIM));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(16.0);
                let open = icon::text_button(ui, Ph::FolderOpen, "Open clips folder", false)
                    .on_hover_text(dir.display().to_string());
                if open.clicked() {
                    let _ = std::fs::create_dir_all(dir);
                    util::open(dir);
                    event = Event::OpenedOutside;
                }
            });
        });
        ui.add_space(6.0);
        if self.items.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(Ph::FilmStrip.text())
                        .font(icon::font(40.0, false))
                        .color(theme::TEXT_DIM.gamma_multiply(0.6)),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Clips and screenshots you save show up here.")
                        .color(theme::TEXT_DIM),
                );
            });
            return event;
        }
        let rows: Vec<(PathBuf, bool, String)> = self
            .items
            .iter()
            .map(|i| {
                let name = i
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (i.path.clone(), i.video, name)
            })
            .collect();
        for (path, video, name) in rows {
            let (rect, resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), egui::Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
            let hot = resp.hovered();
            let on = selected == Some(path.as_path());
            let bg = rect.shrink2(vec2(10.0, 2.0));
            if on {
                ui.painter()
                    .rect_filled(bg, 10.0, theme::ACCENT.gamma_multiply(0.22));
            } else if hot {
                ui.painter().rect_filled(bg, 10.0, theme::BAR_LIGHT);
            }
            let thumb = Rect::from_min_size(
                pos2(rect.left() + 18.0, rect.center().y - THUMB.y / 2.0),
                THUMB,
            );
            ui.painter().rect_filled(thumb, 6.0, theme::BG_DARK);
            let tex = self.thumb(&path, video);
            match tex {
                Some(t) => {
                    // Cabe inteira, sem distorcer.
                    let s = t.size_vec2();
                    let k = (THUMB.x / s.x).min(THUMB.y / s.y);
                    let r = Rect::from_center_size(thumb.center(), s * k);
                    ui.painter().add(
                        egui::epaint::RectShape::filled(r, 6.0, Color32::WHITE).with_texture(
                            t.id(),
                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        ),
                    );
                    if video {
                        // Um play pequeno por cima, para diferenciar do print.
                        let p = ui.painter();
                        let c = r.center();
                        let bg = if hot {
                            theme::ACCENT
                        } else {
                            Color32::from_black_alpha(150)
                        };
                        p.circle_filled(c, 12.0, bg);
                        icon::paint(
                            p,
                            Rect::from_center_size(c + vec2(1.0, 0.0), vec2(12.0, 12.0)),
                            Ph::Play,
                            true,
                            Color32::WHITE,
                        );
                    }
                }
                None => {
                    let p = ui.painter();
                    let c = thumb.center();
                    let (bg, fg) = if hot {
                        (theme::ACCENT, Color32::WHITE)
                    } else {
                        (theme::BAR_LIGHT, theme::TEXT)
                    };
                    p.circle_filled(c, 14.0, bg);
                    let glyph = if video { Ph::Play } else { Ph::Image };
                    icon::paint(
                        p,
                        Rect::from_center_size(
                            c + vec2(if video { 1.0 } else { 0.0 }, 0.0),
                            vec2(14.0, 14.0),
                        ),
                        glyph,
                        true,
                        fg,
                    );
                }
            }
            let x = thumb.right() + 14.0;
            let p = ui.painter_at(rect);
            let (kind, glyph) = if video {
                ("Clip", Ph::VideoCamera)
            } else {
                ("Screenshot", Ph::Camera)
            };
            icon::paint(
                &p,
                Rect::from_min_size(pos2(x, rect.center().y - 17.0), vec2(14.0, 14.0)),
                glyph,
                false,
                theme::TEXT_DIM,
            );
            p.text(
                pos2(x + 20.0, rect.center().y - 10.0),
                egui::Align2::LEFT_CENTER,
                kind,
                theme::text(14.0),
                Color32::WHITE,
            );
            p.text(
                pos2(x, rect.center().y + 11.0),
                egui::Align2::LEFT_CENTER,
                when(&name),
                theme::text(12.0),
                theme::TEXT_DIM,
            );
            let resp = resp.on_hover_text(&name);
            if resp.clicked() {
                event = Event::Show(path.clone(), video);
            }
        }
        event
    }
}

/// "Replay_2026-12-05_23-38-46.mp4" -> "2026-12-05 · 23:38:46" (o `_2` de
/// dois saves no mesmo segundo fica de fora).
pub fn when(name: &str) -> String {
    let stem = name.split('.').next().unwrap_or(name);
    let mut parts = stem.split('_').skip(1);
    let (Some(date), Some(time)) = (parts.next(), parts.next()) else {
        return name.to_string();
    };
    let d: Vec<&str> = date.split('-').collect();
    let t: Vec<&str> = time.split('-').collect();
    if d.len() != 3 || t.len() != 3 {
        return name.to_string();
    }
    format!("{}-{}-{}  ·  {}:{}:{}", d[0], d[1], d[2], t[0], t[1], t[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_our_files_newest_first() {
        let dir = std::env::temp_dir().join(format!("clipr-galeria-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, age) in [
            ("Replay_a.mp4", 30),
            ("Print_b.png", 10),
            ("outro.mp4", 0),
            ("Replay_c.mp4.part", 0),
        ] {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            let t = SystemTime::now() - std::time::Duration::from_secs(age);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        let items = scan(&dir);
        let names: Vec<_> = items
            .iter()
            .map(|i| i.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["Print_b.png", "Replay_a.mp4"]);
        assert!(items[1].video && !items[0].video);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn date_from_name() {
        assert_eq!(
            when("Replay_2026-12-05_23-38-46.mp4"),
            "2026-12-05  ·  23:38:46"
        );
        assert_eq!(
            when("Print_2026-01-02_03-04-05.png"),
            "2026-01-02  ·  03:04:05"
        );
        assert_eq!(
            when("Replay_2026-12-05_23-38-46_2.mp4"),
            "2026-12-05  ·  23:38:46"
        );
        assert_eq!(when("estranho.png"), "estranho.png");
    }
}
