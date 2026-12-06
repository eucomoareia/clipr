//! Cores, fontes e o visual base do overlay: cinzas escuros, pouco contraste
//! e laranja nos destaques (as mesmas cores da suite Slate).

use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke, TextStyle};

pub const BG: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x21);
pub const BG_DARK: Color32 = Color32::from_rgb(0x16, 0x16, 0x18);
pub const BAR: Color32 = Color32::from_rgb(0x27, 0x27, 0x2b);
pub const BAR_LIGHT: Color32 = Color32::from_rgb(0x30, 0x30, 0x35);
pub const BORDER: Color32 = Color32::from_rgb(0x0f, 0x0f, 0x11);
pub const TEXT: Color32 = Color32::from_rgb(0xc8, 0xc8, 0xcc);
/// Texto secundario (contraste de pelo menos 4,5:1 sobre BG e BAR).
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x8e, 0x8e, 0x96);
pub const ACCENT: Color32 = Color32::from_rgb(0xe8, 0x6a, 0x35);
/// Margem padrao.
pub const PAD: f32 = 8.0;

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

pub fn text(size: f32) -> FontId {
    FontId::proportional(size)
}

/// Fonte do sistema: Noto Sans se existir, senao DejaVu Sans, senao a do egui.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    for (name, path) in [
        (
            "noto",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        ),
        ("noto", "/usr/share/fonts/noto/NotoSans-Regular.ttf"),
        ("noto", "/usr/share/fonts/google-noto/NotoSans-Regular.ttf"),
        ("dejavu", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
        ("dejavu", "/usr/share/fonts/TTF/DejaVuSans.ttf"),
        (
            "dejavu",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
        ),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.into(), FontData::from_owned(bytes).into());
            if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
                list.insert(0, name.into());
            }
            break;
        }
    }
    fonts
}

/// Fontes, tamanhos e cores base (o resto do visual fica em `modern_style`).
pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, text(10.5)),
            (TextStyle::Body, text(12.5)),
            (TextStyle::Button, text(12.5)),
            (TextStyle::Heading, text(16.0)),
            (TextStyle::Monospace, mono(12.0)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 4.0);
        style.spacing.window_margin = Margin::same(12);
        let v = &mut style.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = BG;
        v.window_fill = BAR;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.extreme_bg_color = BG_DARK;
        v.faint_bg_color = BAR;
        v.override_text_color = Some(TEXT);
        v.hyperlink_color = ACCENT;
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = BG;
        w.noninteractive.weak_bg_fill = BG;
        w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    });
}

/// Maozinha sobre o que da para clicar (botoes, abas, itens), menos em areas
/// grandes. Chamar no fim do quadro.
pub fn pointer_hand(ctx: &egui::Context) {
    if ctx.dragged_id().is_some() || ctx.output(|o| o.cursor_icon) != egui::CursorIcon::Default {
        return;
    }
    let hit = ctx.viewport(|v| v.hits.click);
    if let Some(w) = hit {
        if w.enabled
            && w.sense.senses_click()
            && w.rect.width() <= 480.0
            && w.rect.height() <= 200.0
        {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }
}
