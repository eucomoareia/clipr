//! Visualizador no meio do overlay: o print ou o clipe escolhido na galeria,
//! com os controles do player embaixo.

use super::icon::{self, Ph};
use super::player::Player;
use super::trim;
use super::{card, gallery, load_png, theme, widgets};
use crate::{service, util};
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Stroke};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};

const HEAD_H: f32 = 52.0;
const FOOT_H: f32 = 56.0;

enum Media {
    /// `None` enquanto carrega; `Some(None)` se nao deu para abrir.
    Image(Option<Option<egui::TextureHandle>>),
    Video(Player, Cut),
}

/// O trecho escolhido na timeline para salvar uma copia cortada.
struct Cut {
    start: f64,
    /// `INFINITY` = ate o fim.
    end: f64,
    drag: Drag,
    /// Hora (do egui) do ultimo pulo ao arrastar uma alca.
    last_jump: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Seek,
    Start,
    End,
}

impl Cut {
    fn new() -> Self {
        Self {
            start: 0.0,
            end: f64::INFINITY,
            drag: Drag::None,
            last_jump: 0.0,
        }
    }

    fn end(&self, dur: f64) -> f64 {
        self.end.min(dur)
    }

    /// Mudou alguma ponta (com folga para nao contar um arrasto minimo).
    fn active(&self, dur: f64) -> bool {
        dur > 0.0 && (self.start > 0.05 || self.end(dur) < dur - 0.05)
    }
}

/// Tocar/pausar respeitando o corte: parado fora do trecho, volta ao inicio
/// dele.
fn toggle(pl: &mut Player, cut: &Cut) {
    let pos = pl.position();
    let (a, b) = (cut.start, cut.end(pl.duration));
    if !pl.playing() && cut.active(pl.duration) && (pos < a || pos >= b - 0.03) {
        pl.seek(a, true);
    } else {
        pl.toggle();
    }
}

pub struct Viewer {
    open: Option<(PathBuf, Media)>,
    tx: Sender<(PathBuf, Option<egui::ColorImage>)>,
    rx: Receiver<(PathBuf, Option<egui::ColorImage>)>,
    muted: bool,
    /// Copia cortada sendo salva: chega aqui o resultado.
    saving: Option<Receiver<Result<PathBuf, String>>>,
}

/// O que o visualizador pede para o overlay fazer.
pub enum Action {
    None,
    /// Abriu o arquivo ou a pasta fora: o overlay fecha.
    OpenedOutside,
    /// Terminou de salvar a copia cortada.
    Trimmed(Result<PathBuf, String>),
}

impl Viewer {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            open: None,
            tx,
            rx,
            muted: false,
            saving: None,
        }
    }

    pub fn current(&self) -> Option<&Path> {
        self.open.as_ref().map(|(p, _)| p.as_path())
    }

    /// Abre um print ou um clipe; `play` comeca tocando.
    pub fn show(&mut self, ctx: &egui::Context, path: &Path, video: bool, play: bool) {
        // Do tamanho da tela, sem passar de 1920 de largura.
        let ppp = ctx.pixels_per_point();
        let screen = ctx.content_rect().size() * ppp;
        let max = [
            (screen.x * 0.6).min(1920.0) as usize,
            (screen.y * 0.8).min(1080.0) as usize,
        ];
        let media = if video {
            Media::Video(Player::open(path, max, play, self.muted), Cut::new())
        } else {
            let (tx, path2, ctx2) = (self.tx.clone(), path.to_path_buf(), ctx.clone());
            std::thread::spawn(move || {
                let img = load_png(&path2, max[0]);
                let _ = tx.send((path2, img));
                ctx2.request_repaint();
            });
            Media::Image(None)
        };
        self.open = Some((path.to_path_buf(), media));
    }

    /// Espaco atalho de tocar/pausar.
    pub fn keys(&mut self, ctx: &egui::Context) {
        if ctx.text_edit_focused() {
            return;
        }
        let space = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space));
        if let (true, Some((_, Media::Video(p, cut)))) = (space, &mut self.open) {
            toggle(p, cut);
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, rect: Rect) -> Action {
        let ctx = ui.ctx().clone();
        for (path, img) in self.rx.try_iter() {
            if let Some((p, Media::Image(slot))) = &mut self.open {
                if *p == path {
                    *slot = Some(
                        img.map(|i| ctx.load_texture("print", i, egui::TextureOptions::LINEAR)),
                    );
                }
            }
        }
        // Antes de tudo: o corte termina mesmo com o visualizador fechado.
        let mut action = Action::None;
        if let Some(rx) = &self.saving {
            match rx.try_recv() {
                Ok(r) => {
                    self.saving = None;
                    action = Action::Trimmed(r);
                }
                Err(mpsc::TryRecvError::Disconnected) => self.saving = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        ui.painter().add(card(theme::BG).paint(rect));
        let Some((path, media)) = &mut self.open else {
            empty(ui, rect);
            return action;
        };
        let path = path.clone();
        let video = matches!(media, Media::Video(..));

        // Cabecalho: tipo, data e botoes.
        let head = Rect::from_min_size(rect.min, vec2(rect.width(), HEAD_H));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (kind, glyph) = if video {
            ("Clip", Ph::VideoCamera)
        } else {
            ("Screenshot", Ph::Camera)
        };
        let p = ui.painter();
        icon::paint(
            p,
            Rect::from_center_size(head.left_center() + vec2(28.0, 0.0), vec2(18.0, 18.0)),
            glyph,
            false,
            theme::TEXT_DIM,
        );
        p.text(
            head.left_center() + vec2(46.0, 0.0),
            egui::Align2::LEFT_CENTER,
            kind,
            theme::text(15.0),
            Color32::WHITE,
        );
        let kind_w = p
            .layout_no_wrap(kind.into(), theme::text(15.0), Color32::WHITE)
            .size()
            .x;
        p.text(
            head.left_center() + vec2(46.0 + kind_w + 12.0, 1.0),
            egui::Align2::LEFT_CENTER,
            gallery::when(&name),
            theme::text(12.5),
            theme::TEXT_DIM,
        );
        p.hline(
            head.x_range(),
            head.bottom(),
            Stroke::new(1.0, theme::BORDER),
        );
        let mut close = false;
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(head.shrink2(vec2(12.0, 0.0)))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                close = icon::button(ui, Ph::X, 18.0, "Close").clicked();
                if icon::button(ui, Ph::FolderOpen, 18.0, "Show in folder").clicked() {
                    if let Some(dir) = path.parent() {
                        util::open(dir);
                    }
                    action = Action::OpenedOutside;
                }
                if icon::button(ui, Ph::ArrowSquareOut, 18.0, "Open in another app").clicked() {
                    util::open(&path);
                    action = Action::OpenedOutside;
                }
            },
        );
        if close {
            self.open = None;
            return action;
        }

        // A midia, cabendo inteira.
        let foot_h = if video { FOOT_H } else { 0.0 };
        let area = Rect::from_min_max(
            pos2(rect.left() + 16.0, head.bottom() + 16.0),
            pos2(rect.right() - 16.0, rect.bottom() - foot_h - 16.0),
        );
        let (tex, error) = match media {
            Media::Image(None) => (None, None),
            Media::Image(Some(t)) => (
                t.clone(),
                t.is_none()
                    .then(|| "Couldn't open this screenshot.".to_string()),
            ),
            Media::Video(pl, _) => (
                pl.frame(&ctx),
                pl.error
                    .as_ref()
                    .map(|e| format!("Couldn't open this clip: {e}")),
            ),
        };
        let shown = match &tex {
            Some(t) => {
                let s = t.size_vec2();
                let k = (area.width() / s.x).min(area.height() / s.y);
                let r = Rect::from_center_size(area.center(), s * k);
                ui.painter().add(
                    egui::epaint::RectShape::filled(r, 8.0, Color32::WHITE)
                        .with_texture(t.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))),
                );
                Some(r)
            }
            None => {
                if let Some(e) = &error {
                    ui.painter().text(
                        area.center(),
                        egui::Align2::CENTER_CENTER,
                        e,
                        theme::text(13.0),
                        theme::TEXT_DIM,
                    );
                } else {
                    ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
                        ui.centered_and_justified(|ui| ui.spinner());
                    });
                }
                None
            }
        };

        if let Media::Video(pl, cut) = media {
            // Com corte, para no fim do trecho.
            if pl.playing() && cut.active(pl.duration) && pl.position() >= cut.end(pl.duration) {
                pl.toggle();
            }
            // Clicar no video toca/pausa.
            if let Some(r) = shown {
                let resp = ui.interact(r, ui.id().with("video"), Sense::click());
                if resp.clicked() {
                    toggle(pl, cut);
                }
                if !pl.playing() {
                    let c = r.center();
                    let p = ui.painter();
                    p.circle_filled(c, 32.0, Color32::from_black_alpha(150));
                    icon::paint(
                        p,
                        Rect::from_center_size(c + vec2(2.0, 0.0), vec2(26.0, 26.0)),
                        Ph::Play,
                        true,
                        Color32::WHITE,
                    );
                }
            }
            let foot = Rect::from_min_max(pos2(rect.left(), rect.bottom() - FOOT_H), rect.max);
            let saving = self.saving.is_some();
            if controls(ui, foot.shrink2(vec2(16.0, 0.0)), pl, cut, saving) {
                self.saving = Some(save_cut(&ctx, &path, cut.start, cut.end(pl.duration)));
            }
            self.muted = pl.muted();
        }
        action
    }
}

/// Tocar/pausar, tempo, timeline com o corte, salvar o corte e mudo.
/// Devolve `true` quando pediram para salvar a copia cortada.
fn controls(ui: &mut egui::Ui, rect: Rect, pl: &mut Player, cut: &mut Cut, saving: bool) -> bool {
    let mut save = false;
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let (glyph, tip) = if pl.playing() {
                (Ph::Pause, "Pause (Space)")
            } else {
                (Ph::Play, "Play (Space)")
            };
            if play_button(ui, glyph, tip).clicked() {
                toggle(pl, cut);
            }
            let pos = pl.position();
            ui.label(
                RichText::new(format!("{} / {}", clock(pos), clock(pl.duration)))
                    .monospace()
                    .size(12.0)
                    .color(theme::TEXT),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (g, tip) = if pl.muted() {
                    (Ph::SpeakerX, "Unmute")
                } else {
                    (Ph::SpeakerSimple, "Mute")
                };
                if icon::button(ui, g, 18.0, tip).clicked() {
                    let m = !pl.muted();
                    pl.set_muted(m);
                }
                // Sempre no mesmo lugar e do mesmo tamanho (senao a timeline
                // encolhe quando o corte comeca e as alcas saem de baixo do
                // mouse); so acendem quando tem um trecho escolhido.
                let dur = pl.duration;
                let active = cut.active(dur);
                let undo = ui
                    .add_enabled_ui(active && !saving, |ui| {
                        icon::button(ui, Ph::X, 16.0, "Undo the cut")
                    })
                    .inner;
                if undo.clicked() {
                    *cut = Cut::new();
                }
                let tip = if saving {
                    "Saving the cut…".to_string()
                } else if active {
                    format!("Save cut ({})", clock((cut.end(dur) - cut.start).round()))
                } else {
                    "Drag the ends of the timeline to pick a part".to_string()
                };
                save = cut_button(ui, active && !saving, saving, &tip).clicked();
                let w = ui.available_width();
                if let Some(t) = timeline(ui, w, pos, dur, cut) {
                    let play = pl.playing();
                    pl.seek(t, play);
                }
            });
        },
    );
    save
}

/// Tesoura de salvar o corte: laranja quando tem um trecho escolhido,
/// apagada sem corte e com um spinner enquanto salva.
fn cut_button(ui: &mut egui::Ui, enabled: bool, saving: bool, tip: &str) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (r, resp) = ui.allocate_exact_size(vec2(34.0, 34.0), sense);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, tip));
    let p = ui.painter();
    if saving {
        egui::Spinner::new()
            .size(16.0)
            .color(theme::TEXT)
            .paint_at(ui, Rect::from_center_size(r.center(), vec2(16.0, 16.0)));
    } else {
        let fg = if enabled {
            let fill = if resp.is_pointer_button_down_on() {
                theme::ACCENT.gamma_multiply(0.8)
            } else if resp.hovered() {
                theme::ACCENT
            } else {
                theme::ACCENT.gamma_multiply(0.88)
            };
            p.rect_filled(r, 8.0, fill);
            Color32::WHITE
        } else {
            theme::TEXT_DIM.gamma_multiply(0.6)
        };
        icon::paint(
            p,
            Rect::from_center_size(r.center(), vec2(18.0, 18.0)),
            Ph::Scissors,
            false,
            fg,
        );
    }
    resp.on_hover_text(tip)
}

fn play_button(ui: &mut egui::Ui, glyph: Ph, tip: &str) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
    let fill = if resp.hovered() {
        theme::ACCENT
    } else {
        theme::ACCENT.gamma_multiply(0.88)
    };
    ui.painter().circle_filled(r.center(), 18.0, fill);
    let off = if glyph == Ph::Play {
        vec2(1.5, 0.0)
    } else {
        vec2(0.0, 0.0)
    };
    icon::paint(
        ui.painter(),
        Rect::from_center_size(r.center() + off, vec2(16.0, 16.0)),
        glyph,
        true,
        Color32::WHITE,
    );
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tip));
    resp.on_hover_text(tip)
}

/// Timeline: a posicao e, nas pontas, as alcas do corte (arrastar uma
/// alca escolhe o trecho; o resto fica apagado). Devolve o tempo para onde
/// pular (ao clicar ou soltar).
fn timeline(ui: &mut egui::Ui, width: f32, pos: f64, dur: f64, cut: &mut Cut) -> Option<f64> {
    const HANDLE_W: f32 = 8.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width.max(60.0), 32.0), Sense::click_and_drag());
    let rail = Rect::from_min_max(
        pos2(rect.left() + HANDLE_W, rect.center().y - 3.0),
        pos2(rect.right() - HANDLE_W, rect.center().y + 3.0),
    );
    let x_of = |t: f64| {
        let k = if dur > 0.0 {
            (t / dur).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        rail.left() + rail.width() * k
    };
    let t_of = |x: f32| (((x - rail.left()) / rail.width()).clamp(0.0, 1.0) as f64) * dur;
    // Antes de saber a duracao (ou com ela menor que o corte), sem inverter.
    let a = cut.start.min(dur);
    let b = cut.end(dur).max(a);
    let (xa, xb) = (x_of(a), x_of(b));
    let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
    let near = |x: f32| pointer.is_some_and(|p| (p.x - x).abs() <= HANDLE_W + 2.0);
    // O que o arrasto/clique mexe: decidido uma vez, onde o botao desceu
    // (no `drag_started` o mouse ja andou e poderia sair de perto da alca).
    if resp.is_pointer_button_down_on() && cut.drag == Drag::None {
        let origin = ui.input(|i| i.pointer.press_origin()).or(pointer);
        let near = |x: f32| origin.is_some_and(|p| (p.x - x).abs() <= HANDLE_W + 2.0);
        cut.drag = if near(xa) && (!near(xb) || origin.is_some_and(|p| p.x < (xa + xb) / 2.0)) {
            Drag::Start
        } else if near(xb) {
            Drag::End
        } else {
            Drag::Seek
        };
    }
    let mut jump = None;
    let min_len = (dur * 0.01).clamp(0.2, 1.0);
    if let Some(p) = resp.interact_pointer_pos() {
        let t = t_of(p.x);
        match cut.drag {
            Drag::Start => {
                cut.start = t.min(b - min_len).max(0.0);
                jump = Some(cut.start);
            }
            Drag::End => {
                let e = t.max(a + min_len).min(dur);
                cut.end = if e >= dur - 0.01 { f64::INFINITY } else { e };
                jump = Some(cut.end(dur));
            }
            _ => {}
        }
    }
    let seek_t = resp.interact_pointer_pos().map(|p| t_of(p.x).clamp(a, b));
    let shown = match (cut.drag, seek_t) {
        (Drag::Seek, Some(t)) if resp.dragged() => t,
        _ => pos,
    };
    let released = resp.drag_stopped() || resp.clicked();
    let drag = cut.drag;
    if released || !resp.is_pointer_button_down_on() {
        cut.drag = Drag::None;
    }

    let p = ui.painter();
    // Trilho todo apagado; o trecho escolhido mais claro; o tocado em laranja.
    p.rect_filled(rail, 3.0, widgets::CONTROL.gamma_multiply(0.7));
    let sel = Rect::from_min_max(pos2(xa, rail.top()), pos2(xb, rail.bottom()));
    p.rect_filled(sel, 3.0, widgets::CONTROL_HOVER);
    let xp = x_of(shown.clamp(a, b));
    if xp > xa {
        p.rect_filled(
            Rect::from_min_max(sel.min, pos2(xp, sel.bottom())),
            3.0,
            theme::ACCENT,
        );
    }
    let cutting = cut.active(dur);
    for (x, which) in [(xa, Drag::Start), (xb, Drag::End)] {
        let hot = drag == which || (drag == Drag::None && near(x) && resp.hovered());
        let h = Rect::from_center_size(pos2(x, rect.center().y), vec2(HANDLE_W, 22.0));
        let fill = if hot {
            Color32::WHITE
        } else if cutting {
            theme::ACCENT
        } else {
            theme::TEXT_DIM
        };
        p.rect_filled(h, 3.0, fill);
        p.vline(
            h.center().x,
            h.shrink(6.0).y_range(),
            Stroke::new(1.5, Color32::from_black_alpha(120)),
        );
    }
    let hot = resp.hovered() || resp.dragged();
    p.circle_filled(
        pos2(xp, rail.center().y),
        if hot { 7.0 } else { 6.0 },
        Color32::WHITE,
    );
    if drag == Drag::None {
        resp.on_hover_text("Drag the ends to cut the clip");
    }
    if released {
        return match drag {
            Drag::Seek | Drag::None => seek_t,
            _ => jump,
        };
    }
    // Arrastando uma alca: mostra o quadro dela (no maximo 10 vezes por
    // segundo, cada pulo reabre o clipe).
    let now = ui.input(|i| i.time);
    let moved = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
    if matches!(drag, Drag::Start | Drag::End) && moved && now - cut.last_jump > 0.1 {
        cut.last_jump = now;
        return jump;
    }
    None
}

/// Salva a copia cortada num processo a parte (`clipr cut`): ela termina
/// mesmo se o overlay fechar no meio. O resultado chega pelo canal.
fn save_cut(
    ctx: &egui::Context,
    src: &Path,
    start: f64,
    end: f64,
) -> Receiver<Result<PathBuf, String>> {
    let (tx, rx) = mpsc::channel();
    let child = Command::new(service::clipr_exe())
        .arg("cut")
        .arg(src)
        .args([format!("{start:.3}"), format!("{end:.3}")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let r = match child {
            Err(e) => Err(e.to_string()),
            Ok(mut child) => {
                let mut line = String::new();
                if let Some(out) = child.stdout.take() {
                    let _ = BufReader::new(out).read_line(&mut line);
                }
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    let _ = e.read_to_string(&mut err);
                }
                let ok = child.wait().is_ok_and(|s| s.success());
                let line = line.trim();
                if ok && !line.is_empty() {
                    Ok(PathBuf::from(line))
                } else {
                    // A ultima linha `error: ...` (antes dela pode vir log do FFmpeg).
                    let lines: Vec<&str> = err
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .collect();
                    let msg = lines
                        .iter()
                        .rev()
                        .find_map(|l| l.strip_prefix("error:"))
                        .or(lines.last().copied())
                        .map(str::trim)
                        .unwrap_or("");
                    Err(if msg.is_empty() {
                        "the cut failed".to_string()
                    } else {
                        msg.to_string()
                    })
                }
            }
        };
        let _ = tx.send(r);
        ctx.request_repaint();
    });
    rx
}

/// `clipr cut ARQUIVO INICIO FIM`: salva ao lado do original so o trecho de
/// INICIO a FIM (segundos), com a hora de agora no nome. Imprime o caminho.
pub fn cut_command(args: &[String]) -> Result<(), String> {
    let [src, start, end] = args else {
        return Err("usage: clipr cut FILE START END (in seconds)".into());
    };
    let src = PathBuf::from(src);
    let num = |s: &str| {
        s.parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(|| format!("invalid time: {s}"))
    };
    let (start, end) = (num(start)?, num(end)?);
    if end <= start {
        return Err("the end must come after the start".into());
    }
    if !src.is_file() {
        return Err(format!("{}: file not found", src.display()));
    }
    let dir = src.parent().map(Path::to_path_buf).unwrap_or_default();
    let dest = util::unique_path(&dir, "Replay", "mp4")?;
    match trim::trim(&src, start, end, &dest) {
        Ok(()) => {
            println!("{}", dest.display());
            Ok(())
        }
        Err(e) => {
            // Tira o nome reservado (vazio) que o unique_path criou.
            let _ = std::fs::remove_file(&dest);
            Err(e)
        }
    }
}

fn clock(s: f64) -> String {
    let s = s.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn empty(ui: &mut egui::Ui, rect: Rect) {
    let c = rect.center();
    let p = ui.painter();
    icon::paint(
        p,
        Rect::from_center_size(c - vec2(0.0, 30.0), vec2(44.0, 44.0)),
        Ph::FilmStrip,
        false,
        theme::TEXT_DIM.gamma_multiply(0.6),
    );
    p.text(
        c + vec2(0.0, 18.0),
        egui::Align2::CENTER_CENTER,
        "Pick a clip or screenshot in the Gallery",
        theme::text(14.0),
        theme::TEXT,
    );
    p.text(
        c + vec2(0.0, 40.0),
        egui::Align2::CENTER_CENTER,
        "It opens right here.",
        theme::text(12.5),
        theme::TEXT_DIM,
    );
}
