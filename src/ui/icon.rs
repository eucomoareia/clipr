//! Icones do overlay: Phosphor (https://phosphoricons.com, licenca MIT,
//! `assets/fonts/phosphor-LICENSE.txt`), desenhados como letras de fonte.
//! As fontes em `assets/fonts` sao um recorte so com os icones daqui; para
//! usar outro, gere o recorte de novo incluindo o codigo dele (pyftsubset
//! com `--unicodes`, a partir das fontes do pacote `@phosphor-icons/web`).

use super::theme;
use egui::{vec2, Color32, FontFamily, FontId, Painter, Rect, Response, Sense, Ui};

const REGULAR: &[u8] = include_bytes!("../../assets/fonts/phosphor-regular.ttf");
const FILL: &[u8] = include_bytes!("../../assets/fonts/phosphor-fill.ttf");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ph {
    Record,
    FloppyDisk,
    Camera,
    Images,
    FilmStrip,
    GearSix,
    X,
    FolderOpen,
    Play,
    Image,
    SpeakerHigh,
    Microphone,
    SlidersHorizontal,
    Power,
    ArrowClockwise,
    Bell,
    VideoCamera,
    Check,
    CaretDown,
    Pause,
    ArrowSquareOut,
    SpeakerX,
    SpeakerSimple,
    Scissors,
}

impl Ph {
    fn char(self) -> char {
        match self {
            Ph::Record => '\u{e3ee}',
            Ph::FloppyDisk => '\u{e248}',
            Ph::Camera => '\u{e10e}',
            Ph::Images => '\u{e836}',
            Ph::FilmStrip => '\u{e792}',
            Ph::GearSix => '\u{e272}',
            Ph::X => '\u{e4f6}',
            Ph::FolderOpen => '\u{e256}',
            Ph::Play => '\u{e3d0}',
            Ph::Image => '\u{e2ca}',
            Ph::SpeakerHigh => '\u{e44a}',
            Ph::Microphone => '\u{e326}',
            Ph::SlidersHorizontal => '\u{e434}',
            Ph::Power => '\u{e3da}',
            Ph::ArrowClockwise => '\u{e036}',
            Ph::Bell => '\u{e0ce}',
            Ph::VideoCamera => '\u{e4da}',
            Ph::Check => '\u{e182}',
            Ph::CaretDown => '\u{e136}',
            Ph::Pause => '\u{e39e}',
            Ph::ArrowSquareOut => '\u{e5de}',
            Ph::SpeakerX => '\u{e458}',
            Ph::SpeakerSimple => '\u{e450}',
            Ph::Scissors => '\u{eae0}',
        }
    }

    pub fn text(self) -> String {
        self.char().to_string()
    }
}

fn family(fill: bool) -> FontFamily {
    FontFamily::Name(if fill { "ph-fill" } else { "ph" }.into())
}

pub fn font(size: f32, fill: bool) -> FontId {
    FontId::new(size, family(fill))
}

pub fn install(ctx: &egui::Context) {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    for (name, data, fill) in [("phosphor", REGULAR, false), ("phosphor-fill", FILL, true)] {
        ctx.add_font(FontInsert::new(
            name,
            egui::FontData::from_static(data),
            vec![InsertFontFamily {
                family: family(fill),
                priority: FontPriority::Highest,
            }],
        ));
    }
}

/// O icone centralizado em `rect`, do tamanho da altura dele.
pub fn paint(p: &Painter, rect: Rect, icon: Ph, fill: bool, color: Color32) {
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        icon.text(),
        font(rect.height(), fill),
        color,
    );
}

/// Botao so com icone, com fundo no hover e dica.
pub fn button(ui: &mut Ui, icon: Ph, size: f32, tip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size + 10.0, size + 10.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), tip));
    let p = ui.painter();
    if ui.is_enabled() && resp.is_pointer_button_down_on() {
        p.rect_filled(rect, 8.0, theme::BAR_LIGHT.gamma_multiply(1.3));
    } else if ui.is_enabled() && resp.hovered() {
        p.rect_filled(rect, 8.0, theme::BAR_LIGHT);
    }
    let color = if !ui.is_enabled() {
        theme::TEXT_DIM.gamma_multiply(0.6)
    } else if resp.hovered() {
        Color32::WHITE
    } else {
        theme::TEXT
    };
    paint(
        p,
        Rect::from_center_size(rect.center(), vec2(size, size)),
        icon,
        false,
        color,
    );
    if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

/// Botao com icone e texto. `primary`: laranja, para a acao principal.
pub fn text_button(ui: &mut Ui, icon: Ph, text: &str, primary: bool) -> Response {
    let enabled = ui.is_enabled();
    let fg = if !enabled {
        theme::TEXT_DIM
    } else if primary {
        Color32::WHITE
    } else {
        theme::TEXT
    };
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &icon.text(),
        0.0,
        egui::TextFormat {
            font_id: font(15.0, false),
            color: fg,
            valign: egui::Align::Center,
            ..Default::default()
        },
    );
    job.append(
        text,
        7.0,
        egui::TextFormat {
            font_id: theme::text(13.0),
            color: fg,
            valign: egui::Align::Center,
            ..Default::default()
        },
    );
    let fill = if !enabled {
        theme::BAR_LIGHT
    } else if primary {
        theme::ACCENT.gamma_multiply(0.9)
    } else {
        theme::BAR_LIGHT
    };
    ui.add(
        egui::Button::new(job)
            .fill(fill)
            .corner_radius(8)
            .min_size(vec2(0.0, 30.0)),
    )
}
