//! Componentes do overlay: chave liga/desliga, slider, dropdown e a linha de
//! opcao (nome a esquerda, controle a direita), num visual mais limpo que o
//! dos widgets padrao do egui.

use super::icon::{self, Ph};
use super::theme;
use egui::{pos2, vec2, Color32, Rect, Response, RichText, Sense, Stroke, Ui};

/// Altura de uma linha de opcao.
pub const ROW_H: f32 = 40.0;
/// Margem das linhas dentro do grupo.
const ROW_PAD: f32 = 14.0;
/// Largura padrao de dropdowns e campos.
pub const FIELD_W: f32 = 210.0;
/// Fundo dos controles (campos, dropdowns, trilho).
pub const CONTROL: Color32 = Color32::from_rgb(0x35, 0x35, 0x3b);
pub const CONTROL_HOVER: Color32 = Color32::from_rgb(0x3f, 0x3f, 0x46);

/// Linha de opcao: nome a esquerda e o controle encostado na direita.
/// `control` roda da direita para a esquerda (o primeiro item fica na ponta).
pub fn row(ui: &mut Ui, label: &str, control: impl FnOnce(&mut Ui)) {
    let full = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), ROW_H));
    // Linha fina entre as opcoes (nao antes da primeira do grupo).
    if full.top() > ui.max_rect().top() + 2.0 {
        ui.painter().hline(
            (full.left() + ROW_PAD)..=(full.right() - ROW_PAD),
            full.top(),
            Stroke::new(1.0, Color32::from_white_alpha(8)),
        );
    }
    let p = ui.painter_at(full);
    p.text(
        pos2(full.left() + ROW_PAD, full.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        theme::text(13.0),
        theme::TEXT,
    );
    if !label.is_empty() {
        let lr = Rect::from_min_size(full.min, vec2(140.0, ROW_H));
        ui.interact(lr, ui.id().with(("linha", label)), Sense::hover())
            .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
    }
    let ctrl = Rect::from_min_max(
        pos2(full.left() + 120.0, full.top()),
        pos2(full.right() - ROW_PAD, full.bottom()),
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(ctrl)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            control(ui)
        },
    );
    ui.advance_cursor_after_rect(full);
}

/// Grupo de opcoes: o nome em cima e as linhas num cartao arredondado.
pub fn group(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    ui.add_space(10.0);
    if !title.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            ui.label(
                RichText::new(title.to_uppercase())
                    .size(11.0)
                    .strong()
                    .extra_letter_spacing(0.6)
                    .color(theme::TEXT_DIM),
            );
        });
        ui.add_space(4.0);
    }
    egui::Frame::new()
        .fill(theme::BAR)
        .corner_radius(12)
        .outer_margin(egui::Margin::symmetric(12, 0))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(4.0);
}

/// Chave liga/desliga, com animacao.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let size = vec2(36.0, 20.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *on, "")
    });
    let t = ui.ctx().animate_bool_with_time(resp.id, *on, 0.12);
    let enabled = ui.is_enabled();
    let off_fill = if resp.hovered() && enabled {
        CONTROL_HOVER
    } else {
        CONTROL
    };
    let mut fill = lerp_color(off_fill, theme::ACCENT, t);
    if !enabled {
        fill = fill.gamma_multiply(0.45);
    }
    let p = ui.painter();
    p.rect_filled(rect, rect.height() / 2.0, fill);
    let r = rect.height() / 2.0 - 3.0;
    let x = egui::lerp((rect.left() + r + 3.0)..=(rect.right() - r - 3.0), t);
    let knob = pos2(x, rect.center().y);
    p.circle_filled(knob + vec2(0.0, 1.0), r, Color32::from_black_alpha(60));
    p.circle_filled(
        knob,
        r,
        if enabled {
            Color32::WHITE
        } else {
            theme::TEXT_DIM
        },
    );
    resp
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        l(a.r(), b.r()),
        l(a.g(), b.g()),
        l(a.b(), b.b()),
        l(a.a(), b.a()),
    )
}

/// Slider de inteiros: trilho fino arredondado, botao branco e o valor em
/// texto a direita (largura fixa, para nao pular).
pub fn slider(
    ui: &mut Ui,
    value: &mut u32,
    lo: u32,
    hi: u32,
    suffix: &str,
    rail_w: f32,
) -> Response {
    const VALUE_W: f32 = 52.0;
    let h = 22.0;
    let (rect, mut resp) =
        ui.allocate_exact_size(vec2(rail_w + 8.0 + VALUE_W, h), Sense::click_and_drag());
    let rail = Rect::from_min_max(
        pos2(rect.left() + 7.0, rect.center().y - 2.5),
        pos2(rect.left() + rail_w - 7.0, rect.center().y + 2.5),
    );
    let enabled = ui.is_enabled();
    if enabled && (resp.dragged() || resp.clicked()) {
        if let Some(pos) = resp.interact_pointer_pos() {
            let t = ((pos.x - rail.left()) / rail.width()).clamp(0.0, 1.0);
            let v = (lo as f32 + t * (hi - lo) as f32).round() as u32;
            if v != *value {
                *value = v;
                resp.mark_changed();
            }
        }
    }
    // Setas do teclado quando tem foco.
    if enabled && resp.has_focus() {
        let (l, r) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
            )
        });
        if l && *value > lo {
            *value -= 1;
            resp.mark_changed();
        }
        if r && *value < hi {
            *value += 1;
            resp.mark_changed();
        }
    }
    let shown = (*value).clamp(lo, hi);
    resp.widget_info(|| egui::WidgetInfo::slider(enabled, shown as f64, ""));
    let t = (shown - lo) as f32 / (hi - lo).max(1) as f32;
    let p = ui.painter();
    p.rect_filled(rail, 3.0, CONTROL);
    let mut filled = rail;
    filled.set_right(rail.left() + rail.width() * t);
    let accent = if enabled {
        theme::ACCENT
    } else {
        theme::TEXT_DIM.gamma_multiply(0.5)
    };
    p.rect_filled(filled, 3.0, accent);
    let hot = enabled && (resp.hovered() || resp.dragged());
    let kr = if hot { 8.0 } else { 7.0 };
    let knob = pos2(filled.right(), rail.center().y);
    p.circle_filled(knob + vec2(0.0, 1.0), kr, Color32::from_black_alpha(70));
    p.circle_filled(
        knob,
        kr,
        if enabled {
            Color32::WHITE
        } else {
            theme::TEXT_DIM
        },
    );
    let text_color = if enabled {
        Color32::WHITE
    } else {
        theme::TEXT_DIM
    };
    p.text(
        pos2(rect.right(), rect.center().y),
        egui::Align2::RIGHT_CENTER,
        format!("{shown}{suffix}"),
        theme::text(12.5),
        text_color,
    );
    resp
}

/// Dropdown no visual do overlay: seta do Phosphor no lugar do triangulo.
pub fn combo(id: &str, width: f32, selected: impl Into<egui::WidgetText>) -> egui::ComboBox {
    egui::ComboBox::from_id_salt(id)
        .width(width)
        .height(320.0)
        .truncate()
        .selected_text(selected)
        .icon(|ui, rect, visuals, open| {
            let c = rect.center();
            let r = Rect::from_center_size(c, vec2(13.0, 13.0));
            let color = if open {
                theme::ACCENT
            } else {
                visuals.fg_stroke.color
            };
            icon::paint(ui.painter(), r, Ph::CaretDown, false, color);
        })
}

/// Botao de atalho, com cara de tecla.
pub fn keycap(ui: &mut Ui, text: RichText, capturing: bool, width: f32) -> Response {
    let btn = egui::Button::new(text)
        .min_size(vec2(width, 28.0))
        .corner_radius(8)
        .selected(capturing);
    let btn = if capturing {
        btn.stroke(Stroke::new(1.0, theme::ACCENT))
    } else {
        btn
    };
    ui.add(btn)
}
