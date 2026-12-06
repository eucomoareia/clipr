//! Avisos no canto de baixo que somem sozinhos (erros ficam mais tempo).
//! Clicar num aviso fecha.

use super::theme;
use egui::Color32;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Toasts {
    items: Vec<(String, bool, Instant)>,
}

fn life(error: bool) -> f32 {
    if error {
        8.0
    } else {
        4.0
    }
}

impl Toasts {
    /// Mostra `text` (erro em vermelho). O mesmo texto nao aparece duas vezes.
    pub fn push(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        self.items.retain(|t| t.0 != text);
        self.items.push((text, error, Instant::now()));
        if self.items.len() > 4 {
            self.items.drain(..self.items.len() - 4);
        }
    }

    /// Tira os vencidos e pede repaint enquanto houver algum.
    pub fn tick(&mut self, ctx: &egui::Context) {
        self.items
            .retain(|(_, error, born)| born.elapsed() < Duration::from_secs_f32(life(*error)));
        if !self.items.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context) {
        let screen = ctx.content_rect();
        let mut y = screen.bottom() - 16.0;
        let mut close = None;
        for (i, (text, error, born)) in self.items.iter().enumerate().rev() {
            let age = born.elapsed().as_secs_f32();
            let alpha = ((life(*error) - age) / 0.4).clamp(0.0, 1.0) * (age / 0.15).clamp(0.0, 1.0);
            let galley =
                ctx.fonts_mut(|f| f.layout(text.clone(), theme::text(12.5), Color32::WHITE, 360.0));
            let size = galley.size() + egui::vec2(32.0, 20.0);
            let pos = egui::pos2(screen.center().x - size.x / 2.0, y - size.y);
            // Numa area por cima de tudo: o clique que fecha o aviso nao
            // chega no que esta embaixo (a timeline do visualizador, por ex.).
            let resp = egui::Area::new(egui::Id::new(("toast", i)))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .show(ctx, |ui| {
                    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                    let (bg, mark) = if *error {
                        (
                            Color32::from_rgb(110, 30, 34),
                            Color32::from_rgb(240, 90, 80),
                        )
                    } else {
                        (theme::BAR_LIGHT, theme::ACCENT)
                    };
                    let painter = ui.painter();
                    painter.rect_filled(rect, 10.0, bg.gamma_multiply(alpha));
                    painter.circle_filled(
                        egui::pos2(rect.left() + 14.0, rect.center().y),
                        3.5,
                        mark.gamma_multiply(alpha),
                    );
                    painter.galley(
                        rect.min + egui::vec2(24.0, 10.0),
                        galley,
                        Color32::WHITE.gamma_multiply(alpha),
                    );
                    resp
                })
                .inner;
            if resp.clicked() {
                close = Some(i);
            }
            y = pos.y - 8.0;
        }
        if let Some(i) = close {
            self.items.remove(i);
        }
    }
}
