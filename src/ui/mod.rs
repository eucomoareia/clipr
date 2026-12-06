//! O overlay do clipr (`clipr`, ou `clipr overlay` no atalho Alt+Z): cobre a
//! tela por cima do jogo, como o overlay da NVIDIA. Na barra de cima, ao lado
//! da logo, ficam ligar/desligar (com o estado) e as acoes (salvar clipe,
//! print); no meio, o visualizador de clipes e prints; a esquerda, o mixer; a
//! direita, um cartao com abas (gravacao, galeria, configuracoes). Chamar de
//! novo fecha. Cores da suite Slate, em cartoes arredondados.

mod audio;
mod gallery;
mod icon;
mod player;
mod settings;
mod theme;
mod toasts;
mod trim;
mod viewer;
mod widgets;

use crate::config::{Config, CODECS, VERSION};
use crate::monitors::{self, Monitor};
use crate::{ipc, keys, service, util};
use egui::{pos2, vec2, Color32, Rect, RichText, Stroke};
use icon::Ph;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use toasts::Toasts;

/// O vermelho de erro dos avisos da suite.
const ERROR: Color32 = Color32::from_rgb(240, 90, 80);
/// Largura das colunas dos lados (mixer e painel).
const PANEL_W: f32 = 400.0;
/// Distancia dos cartoes ate a borda da tela, e entre eles.
const MARGIN: f32 = 16.0;
const GAP: f32 = 12.0;
const BAR_H: f32 = 52.0;
const TITLE_H: f32 = 52.0;
/// Cantos dos cartoes.
const RADIUS: u8 = 14;

/// Os paineis do lado.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Panel {
    Replay,
    Gallery,
    Settings,
}

impl Panel {
    const ALL: [Panel; 3] = [Panel::Replay, Panel::Gallery, Panel::Settings];

    fn title(self) -> &'static str {
        match self {
            Panel::Replay => "Recording",
            Panel::Gallery => "Gallery",
            Panel::Settings => "Settings",
        }
    }
    fn icon(self) -> Ph {
        match self {
            Panel::Replay => Ph::SlidersHorizontal,
            Panel::Gallery => Ph::Images,
            Panel::Settings => Ph::GearSix,
        }
    }
    fn id(self) -> &'static str {
        match self {
            Panel::Replay => "replay",
            Panel::Gallery => "galeria",
            Panel::Settings => "config",
        }
    }
    fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == s.trim())
    }
}

/// Fonte do logo: Hypik, de Matt Wilson (livre para uso pessoal e comercial,
/// veja `assets/fonts/hypik-readme.txt`). So tem as letras de A a Z.
const LOGO_FONT: &[u8] = include_bytes!("../../assets/fonts/hypik.otf");

fn logo_family() -> egui::FontFamily {
    egui::FontFamily::Name("logo".into())
}

fn add_logo_font(ctx: &egui::Context) {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    ctx.add_font(FontInsert::new(
        "hypik",
        egui::FontData::from_static(LOGO_FONT),
        vec![InsertFontFamily {
            family: logo_family(),
            priority: FontPriority::Highest,
        }],
    ));
}

/// O ultimo painel aberto fica lembrado aqui.
fn panel_file() -> PathBuf {
    crate::config::path().with_file_name("overlay")
}

fn overlay_socket() -> PathBuf {
    ipc::socket_path().with_file_name("clipr-overlay.sock")
}

pub fn run() -> Result<(), String> {
    // Ja tem um overlay aberto: o atalho fecha ele.
    let sock = overlay_socket();
    if let Ok(mut s) = UnixStream::connect(&sock) {
        let _ = writeln!(s, "close");
        return Ok(());
    }
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).ok();

    let screenshot = std::env::var_os("CLIPR_SCREENSHOT").map(PathBuf::from);
    let panel = match std::env::var("CLIPR_PANEL") {
        Ok(p) => Panel::from_id(&p),
        Err(_) => std::fs::read_to_string(panel_file())
            .ok()
            .and_then(|s| Panel::from_id(&s)),
    };
    let viewport = egui::ViewportBuilder::default()
        .with_decorations(false)
        .with_transparent(true)
        .with_title("clipr")
        .with_app_id("clipr");
    // A foto de teste sai numa janela de tamanho conhecido.
    // Maximizada, nao em tela cheia: no GNOME com NVIDIA a janela em tela
    // cheia sai opaca (fundo preto) e o jogo some atras dela.
    let viewport = if screenshot.is_some() {
        viewport.with_inner_size([1600.0, 900.0])
    } else {
        viewport.with_maximized(true)
    };
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let result = eframe::run_native(
        "clipr",
        options,
        Box::new(move |cc| {
            Ok(Box::new(App::new(
                &cc.egui_ctx,
                listener,
                screenshot,
                panel,
            )))
        }),
    );
    let _ = std::fs::remove_file(&sock);
    result.map_err(|e| format!("couldn't open the overlay: {e}"))
}

/// `clipr cut ARQUIVO INICIO FIM`: o "Save cut" do visualizador roda isto
/// num processo a parte, para terminar mesmo se o overlay fechar.
pub fn cut(args: &[String]) -> Result<(), String> {
    viewer::cut_command(args)
}

/// O que a thread de fundo descobre sobre o replay.
#[derive(Clone, Default)]
struct Status {
    loaded: bool,
    /// Estado do servico no systemd.
    state: String,
    unit_ok: bool,
    last_error: Option<String>,
    /// Resposta do `status` do replay (vazio se nao respondeu).
    live: HashMap<String, String>,
}

impl Status {
    fn get(&self, k: &str) -> &str {
        self.live.get(k).map(String::as_str).unwrap_or("")
    }
    fn running(&self) -> bool {
        self.get("width").parse::<u32>().unwrap_or(0) > 0
    }
    fn level(&self, k: &str) -> f32 {
        self.get(k).parse().unwrap_or(0.0)
    }
}

/// O socket do replay e consultado a cada 80 ms (para os medidores); o
/// systemd, a cada segundo.
fn poll_status(shared: Arc<Mutex<Status>>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let mut slow = Instant::now() - Duration::from_secs(10);
        let (mut state, mut unit_ok, mut last_error) = (String::new(), false, None);
        loop {
            if slow.elapsed() >= Duration::from_secs(1) {
                slow = Instant::now();
                state = service::state();
                unit_ok = service::unit_up_to_date();
                last_error = (state == "failed").then(service::last_error).flatten();
            }
            let live = ipc::request("status", Duration::from_millis(500))
                .map(|s| ipc::parse_fields(&s).into_iter().collect())
                .unwrap_or_default();
            *shared.lock().unwrap() = Status {
                loaded: true,
                state: state.clone(),
                unit_ok,
                last_error: last_error.clone(),
                live,
            };
            ctx.request_repaint();
            std::thread::sleep(Duration::from_millis(80));
        }
    });
}

#[derive(Clone, Copy, PartialEq)]
enum KeyField {
    Clip,
    Print,
    Overlay,
}

/// Resultado de um trabalho feito fora da thread da janela.
enum Done {
    /// Aplicar, ligar ou desligar: libera os botoes.
    Service(Result<String, String>),
    /// Salvar clipe: vira aviso e atualiza a galeria.
    Action(Result<String, String>),
}

/// Pergunta antes de algo que nao tem volta facil.
#[derive(Clone, Copy, PartialEq)]
enum Confirm {
    Uninstall,
}

struct App {
    cfg: Config,
    saved: Config,
    dir_text: String,
    monitors: Vec<Monitor>,
    status: Arc<Mutex<Status>>,
    capturing: Option<KeyField>,
    confirm: Option<Confirm>,
    busy: bool,
    done_tx: Sender<Done>,
    done_rx: Receiver<Done>,
    toasts: Toasts,
    panel: Panel,
    /// Outro `clipr overlay` pediu para fechar.
    close: Arc<AtomicBool>,
    /// Quando o overlay abriu: esse trecho sai do fim do clipe salvo daqui.
    opened: Instant,
    mixer: audio::Mixer,
    gallery: gallery::Gallery,
    /// O print ou clipe aberto no meio da tela.
    viewer: viewer::Viewer,
    /// `CLIPR_SCREENSHOT=foto.png`: salva a janela e fecha (para conferir o visual).
    screenshot: Option<PathBuf>,
    shot_sent: bool,
}

impl App {
    fn new(
        ctx: &egui::Context,
        listener: Option<UnixListener>,
        screenshot: Option<PathBuf>,
        panel: Option<Panel>,
    ) -> Self {
        theme::apply(ctx);
        modern_style(ctx);
        add_logo_font(ctx);
        icon::install(ctx);
        let saved = Config::load();
        let status = Arc::new(Mutex::new(Status::default()));
        poll_status(status.clone(), ctx.clone());
        let close = Arc::new(AtomicBool::new(false));
        if let Some(l) = listener {
            let (close, ctx) = (close.clone(), ctx.clone());
            std::thread::spawn(move || {
                for conn in l.incoming().flatten() {
                    drop(conn);
                    close.store(true, Ordering::Relaxed);
                    ctx.request_repaint();
                }
            });
        }
        let (done_tx, done_rx) = mpsc::channel();
        let gallery = gallery::Gallery::new(ctx, &saved.dir);
        let mut app = Self {
            dir_text: saved.dir.display().to_string(),
            cfg: saved.clone(),
            saved,
            monitors: monitors::monitors(),
            status,
            capturing: None,
            confirm: None,
            busy: false,
            done_tx,
            done_rx,
            toasts: Toasts::default(),
            panel: Panel::Replay,
            close,
            opened: Instant::now(),
            mixer: audio::Mixer::start(ctx),
            gallery,
            viewer: viewer::Viewer::new(),
            screenshot,
            shot_sent: false,
        };
        app.open_panel(panel.unwrap_or(Panel::Replay));
        // Abre com o mais recente, parado (`CLIPR_VIEW=arquivo` abre outro,
        // tocando: para conferir o player).
        let pick = std::env::var_os("CLIPR_VIEW")
            .map(PathBuf::from)
            .map(|p| (p.extension().is_some_and(|e| e == "mp4"), p, true))
            .or_else(|| app.gallery.newest().map(|(p, v)| (v, p, false)));
        if let Some((video, path, play)) = pick {
            app.viewer.show(ctx, &path, video, play);
        }
        app
    }

    fn open_panel(&mut self, panel: Panel) {
        self.panel = panel;
        if panel == Panel::Gallery {
            self.gallery.rescan(&self.saved.dir);
        }
        if self.screenshot.is_none() {
            let _ = std::fs::write(panel_file(), panel.id());
        }
    }

    fn spawn(&mut self, ctx: &egui::Context, job: impl FnOnce() -> Done + Send + 'static) {
        let tx = self.done_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }

    fn apply(&mut self, ctx: &egui::Context) {
        let mut cfg = self.cfg.clone();
        cfg.dir = util::expand_tilde(self.dir_text.trim());
        let saved = self.saved.clone();
        let st = self.status.lock().unwrap().clone();
        self.busy = true;
        self.spawn(ctx, move || Done::Service(apply(cfg, saved, st)));
    }

    /// Para so o replay; atalhos e configuracao ficam.
    fn stop_replay(&mut self, ctx: &egui::Context) {
        self.busy = true;
        self.spawn(ctx, || {
            Done::Service(service::stop().map(|()| "Replay turned off.".to_string()))
        });
    }

    fn uninstall(&mut self, ctx: &egui::Context) {
        self.busy = true;
        self.spawn(ctx, || {
            Done::Service(service::uninstall().map(|()| "Replay turned off.".to_string()))
        });
    }

    /// Salva o clipe como o atalho faz (`clipr save`, com som e notificacao),
    /// sem o trecho em que o overlay esta aberto.
    fn save_clip(&mut self, ctx: &egui::Context) {
        let trim = self.opened.elapsed().as_secs_f64() + 0.2;
        let child = Command::new(service::clipr_exe())
            .args(["save", "--trim", &format!("{trim:.2}")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                self.toasts.push(format!("Couldn't save: {e}"), true);
                return;
            }
        };
        self.spawn(ctx, move || {
            // O `clipr save` imprime o caminho e fica esperando o clique na
            // notificacao; aqui so interessa a primeira linha.
            let mut line = String::new();
            if let Some(out) = child.stdout.take() {
                let _ = BufReader::new(out).read_line(&mut line);
            }
            let path = line.trim();
            if !path.is_empty() {
                let name = Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                return Done::Action(Ok(format!("Clip saved: {name}")));
            }
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
            let _ = child.wait();
            let err = err.trim().trim_start_matches("error:").trim();
            Done::Action(Err(if err.is_empty() {
                "the clip failed".to_string()
            } else {
                err.to_string()
            }))
        });
    }

    /// O print sai depois que o overlay some da tela.
    fn print(&mut self, ctx: &egui::Context) {
        let _ = Command::new(service::clipr_exe())
            .args(["print", "--delay-ms", "400"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn finish_jobs(&mut self) {
        while let Ok(done) = self.done_rx.try_recv() {
            let result = match done {
                Done::Service(r) => {
                    self.busy = false;
                    self.saved = Config::load();
                    self.cfg.version = self.saved.version;
                    r
                }
                Done::Action(r) => {
                    self.gallery.rescan(&self.saved.dir);
                    r
                }
            };
            match result {
                Ok(m) => self.toasts.push(m, false),
                Err(e) => self.toasts.push(capitalize(&e), true),
            }
        }
    }

    fn capture_key(&mut self, ctx: &egui::Context) {
        let Some(field) = self.capturing else { return };
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = ev
            else {
                continue;
            };
            if key == egui::Key::Escape {
                self.capturing = None;
                return;
            }
            let Some(name) = gtk_key_name(key) else {
                continue;
            };
            let mut accel = String::new();
            if modifiers.ctrl {
                accel.push_str("<Control>");
            }
            if modifiers.alt {
                accel.push_str("<Alt>");
            }
            if modifiers.shift {
                accel.push_str("<Shift>");
            }
            accel.push_str(&name);
            *self.key_mut(field) = accel;
            self.capturing = None;
            return;
        }
    }

    fn key_mut(&mut self, field: KeyField) -> &mut String {
        match field {
            KeyField::Clip => &mut self.cfg.key,
            KeyField::Print => &mut self.cfg.print_key,
            KeyField::Overlay => &mut self.cfg.overlay_key,
        }
    }

    fn dirty(&self) -> bool {
        let mut c = self.cfg.clone();
        c.dir = util::expand_tilde(self.dir_text.trim());
        c.version = self.saved.version;
        c != self.saved
    }

    fn open_dir(&self) {
        let dir = util::expand_tilde(self.dir_text.trim());
        let _ = std::fs::create_dir_all(&dir);
        util::open(&dir);
    }

    fn screenshot_hook(&mut self, ctx: &egui::Context) {
        let Some(path) = self.screenshot.clone() else {
            return;
        };
        // Depois de 1,5 s, para o mixer e as miniaturas ja terem chegado.
        if !self.shot_sent && self.opened.elapsed() > Duration::from_millis(1500) {
            self.shot_sent = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        let shot = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = shot {
            if let Err(e) = save_png(&path, &img) {
                eprintln!("error: {}: {e}", path.display());
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint();
    }
}

fn save_png(path: &Path, img: &egui::ColorImage) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(
        std::io::BufWriter::new(file),
        img.size[0] as u32,
        img.size[1] as u32,
    );
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = img.pixels.iter().flat_map(|p| p.to_array()).collect();
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    w.write_image_data(&bytes).map_err(|e| e.to_string())
}

/// Le um PNG e reduz para no maximo `max_w` de largura (media dos pixels).
fn load_png(path: &Path, max_w: usize) -> Option<egui::ColorImage> {
    let file = std::fs::File::open(path).ok()?;
    let mut dec = png::Decoder::new(BufReader::new(file));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return None,
    };
    if w == 0 || h == 0 {
        return None;
    }
    let stride = info.line_size;
    let scale = (w as f32 / max_w.max(1) as f32).max(1.0);
    let ow = ((w as f32 / scale).round() as usize).max(1);
    let oh = ((h as f32 / scale).round() as usize).max(1);
    // Ate 4 x 4 amostras por pixel de saida.
    let taps = (scale.ceil() as usize).clamp(1, 4);
    let mut rgba = Vec::with_capacity(ow * oh * 4);
    for y in 0..oh {
        for x in 0..ow {
            let mut acc = [0u32; 4];
            for ty in 0..taps {
                for tx in 0..taps {
                    let fx = (x as f32 + (tx as f32 + 0.5) / taps as f32) * scale;
                    let fy = (y as f32 + (ty as f32 + 0.5) / taps as f32) * scale;
                    let (sx, sy) = ((fx as usize).min(w - 1), (fy as usize).min(h - 1));
                    let p = &buf[sy * stride + sx * ch..][..ch];
                    let px = match ch {
                        1 => [p[0], p[0], p[0], 255],
                        2 => [p[0], p[0], p[0], p[1]],
                        3 => [p[0], p[1], p[2], 255],
                        _ => [p[0], p[1], p[2], p[3]],
                    };
                    for (a, v) in acc.iter_mut().zip(px) {
                        *a += v as u32;
                    }
                }
            }
            let n = (taps * taps) as u32;
            rgba.extend(acc.iter().map(|a| (a / n) as u8));
        }
    }
    Some(egui::ColorImage::from_rgba_unmultiplied([ow, oh], &rgba))
}

/// O que o botao Aplicar faz (roda numa thread).
fn apply(cfg: Config, saved: Config, st: Status) -> Result<String, String> {
    cfg.validate()?;
    let running_ok = st.running() && st.unit_ok && saved.version == VERSION;
    let restart = !running_ok || cfg.needs_restart(&saved);
    if restart {
        service::install(&cfg)?;
    } else {
        cfg.save()?;
        if cfg.autostart != saved.autostart {
            service::set_autostart(cfg.autostart)?;
        }
        // Volumes mudam na hora, sem reiniciar.
        let _ = ipc::request("reload", Duration::from_secs(2));
    }
    let mut msg = if restart {
        "Replay on.".to_string()
    } else {
        "Saved.".to_string()
    };
    if keys::apply(&cfg, &service::clipr_exe()).is_err() {
        msg.push_str(" Couldn't create the shortcuts.");
    }
    Ok(msg)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Nome da tecla no formato do GNOME; `None` para teclas que nao servem.
fn gtk_key_name(key: egui::Key) -> Option<String> {
    use egui::Key::*;
    let fixed = match key {
        Space => "space",
        Enter => "Return",
        Tab => "Tab",
        Backspace => "BackSpace",
        Insert => "Insert",
        Delete => "Delete",
        Home => "Home",
        End => "End",
        PageUp => "Page_Up",
        PageDown => "Page_Down",
        ArrowUp => "Up",
        ArrowDown => "Down",
        ArrowLeft => "Left",
        ArrowRight => "Right",
        _ => "",
    };
    if !fixed.is_empty() {
        return Some(fixed.to_string());
    }
    let name = key.name();
    let is_f =
        name.len() > 1 && name.starts_with('F') && name[1..].chars().all(|c| c.is_ascii_digit());
    if is_f {
        Some(name.to_string())
    } else if name.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric()) {
        Some(name.to_ascii_lowercase())
    } else {
        None
    }
}

/// A mesma cor com outra opacidade.
fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Cartao flutuante: cantos arredondados, contorno fino e sombra suave.
fn card(fill: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(RADIUS)
        .stroke(Stroke::new(1.0, Color32::from_white_alpha(14)))
        .shadow(egui::Shadow {
            offset: [0, 10],
            blur: 30,
            spread: 0,
            color: Color32::from_black_alpha(120),
        })
}

/// Visual dos widgets padrao (botoes, campos, dropdowns e suas listas):
/// cantos redondos, sem contorno, controles preenchidos nas cores do Slate.
fn modern_style(ctx: &egui::Context) {
    use egui::CornerRadius;
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = vec2(12.0, 5.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.menu_margin = egui::Margin::same(6);
        s.spacing.combo_height = 320.0;
        let v = &mut s.visuals;
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(10);
        v.window_fill = Color32::from_rgb(0x2a, 0x2a, 0x30);
        v.window_stroke = Stroke::new(1.0, Color32::from_white_alpha(14));
        v.popup_shadow = egui::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(140),
        };
        v.extreme_bg_color = Color32::from_rgb(0x1b, 0x1b, 0x1f);
        v.selection.bg_fill = alpha(theme::ACCENT, 70);
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.text_edit_bg_color = Some(Color32::from_rgb(0x1b, 0x1b, 0x1f));
        let w = &mut v.widgets;
        for (state, fill, fg) in [
            (&mut w.inactive, widgets::CONTROL, theme::TEXT),
            (&mut w.hovered, widgets::CONTROL_HOVER, Color32::WHITE),
            (
                &mut w.active,
                Color32::from_rgb(0x48, 0x48, 0x50),
                Color32::WHITE,
            ),
            (&mut w.open, widgets::CONTROL_HOVER, Color32::WHITE),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.fg_stroke = Stroke::new(1.0, fg);
            // Sem contorno e sem expansao: o item da lista do dropdown tem o
            // mesmo tamanho com e sem hover (o egui soma `expansion - borda`
            // so no item sem moldura).
            state.bg_stroke = Stroke::NONE;
            state.expansion = 0.0;
            state.corner_radius = CornerRadius::same(8);
        }
        w.noninteractive.corner_radius = CornerRadius::same(8);
    });
}

pub(super) use widgets::group;

/// Onde fica cada cartao na tela.
struct Layout {
    bar: Rect,
    center: Rect,
    panel: Rect,
    mixer: Rect,
}

/// O mixer numa coluna a esquerda, o painel com abas numa a direita (as duas
/// com a altura toda) e o visualizador no meio.
fn layout(screen: Rect) -> Layout {
    let bar = Rect::from_min_max(
        screen.min + vec2(MARGIN, MARGIN),
        pos2(screen.right() - MARGIN, screen.top() + MARGIN + BAR_H),
    );
    let w = PANEL_W.min(screen.width() * 0.3);
    let (top, bottom) = (bar.bottom() + GAP, screen.bottom() - MARGIN);
    let mixer = Rect::from_min_max(pos2(bar.left(), top), pos2(bar.left() + w, bottom));
    let panel = Rect::from_min_max(pos2(bar.right() - w, top), pos2(bar.right(), bottom));
    Layout {
        bar,
        center: Rect::from_min_max(
            pos2(mixer.right() + GAP, top),
            pos2(panel.left() - GAP, bottom),
        ),
        panel,
        mixer,
    }
}

/// Nome do cartao no alto, com icone e uma linha embaixo.
fn card_title(ui: &egui::Ui, rect: Rect, icon: Ph, title: &str) {
    let r = Rect::from_min_size(rect.min, vec2(rect.width(), TITLE_H));
    let p = ui.painter();
    icon::paint(
        p,
        Rect::from_center_size(r.left_center() + vec2(28.0, 0.0), vec2(18.0, 18.0)),
        icon,
        false,
        theme::TEXT_DIM,
    );
    p.text(
        r.left_center() + vec2(46.0, 0.0),
        egui::Align2::LEFT_CENTER,
        title,
        theme::text(15.0),
        Color32::WHITE,
    );
    p.hline(r.x_range(), r.bottom(), Stroke::new(1.0, theme::BORDER));
}

/// Parte rolavel de um cartao, abaixo do titulo.
fn card_body<R>(
    ui: &mut egui::Ui,
    rect: Rect,
    id: &str,
    scroll_bar: bool,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    use egui::scroll_area::ScrollBarVisibility;
    let bar = if scroll_bar {
        ScrollBarVisibility::VisibleWhenNeeded
    } else {
        ScrollBarVisibility::AlwaysHidden
    };
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect).id_salt(id), |ui| {
        let out = egui::ScrollArea::vertical()
            .id_salt(id)
            .auto_shrink([false, false])
            .scroll_bar_visibility(bar)
            .show(ui, |ui| {
                ui.add_space(4.0);
                let r = add(ui);
                ui.add_space(6.0);
                r
            });
        out.inner
    })
    .inner
}

impl App {
    /// Altura do pe do cartao do lado (Aplicar), quando tem.
    fn foot_h(&self) -> f32 {
        match self.panel {
            Panel::Replay | Panel::Settings => 52.0,
            Panel::Gallery => 0.0,
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Transparente: o jogo aparece por tras, escurecido.
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.finish_jobs();
        let st = self.status.lock().unwrap().clone();
        if self.close.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Esc fecha o overlay (ou so cancela a captura de um atalho).
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if self.capturing.is_some() {
            self.capture_key(&ctx);
        } else {
            if self.confirm.is_none() {
                if esc {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                self.viewer.keys(&ctx);
            }
        }

        let screen = ui.max_rect();
        ui.painter()
            .rect_filled(screen, 0.0, Color32::from_black_alpha(165));
        let l = layout(screen);

        ui.painter()
            .add(card(alpha(theme::BG_DARK, 240)).paint(l.bar));
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(l.bar.shrink2(vec2(18.0, 0.0))),
            |ui| self.top_bar(ui, &ctx, &st),
        );
        match self.viewer.ui(ui, l.center) {
            viewer::Action::None => {}
            viewer::Action::OpenedOutside => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            viewer::Action::Trimmed(Ok(path)) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.toasts.push(format!("Cut saved: {name}"), false);
                self.gallery.rescan(&self.saved.dir);
            }
            viewer::Action::Trimmed(Err(e)) => self
                .toasts
                .push(format!("Couldn't save the cut: {e}"), true),
        }
        ui.painter().add(card(theme::BG).paint(l.panel));
        self.side_panel(ui, &ctx, &st, l.panel);
        ui.painter().add(card(theme::BG).paint(l.mixer));
        card_title(ui, l.mixer, Ph::SpeakerHigh, "Mixer");
        let body = Rect::from_min_max(
            pos2(l.mixer.left(), l.mixer.top() + TITLE_H + 1.0),
            l.mixer.max - vec2(0.0, 10.0),
        );
        card_body(ui, body, "mixer", true, |ui| self.mixer.ui(ui));

        if self.confirm.is_some() {
            self.confirm_dialog(&ctx);
        }
        self.toasts.tick(&ctx);
        self.toasts.ui(&ctx);
        self.screenshot_hook(&ctx);
        theme::pointer_hand(&ctx);
        // O relogio da barra.
        ctx.request_repaint_after(Duration::from_secs(1));
    }
}

/// Lado dos botoes redondos da barra de cima.
const BAR_BTN: f32 = 36.0;

impl App {
    fn top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, st: &Status) {
        ui.horizontal_centered(|ui| {
            // A fonte inclina as letras para a esquerda do ponto de partida.
            ui.add_space(4.0);
            ui.label(
                RichText::new("CLIPR")
                    .font(egui::FontId::new(26.0, logo_family()))
                    .color(Color32::WHITE),
            );
            ui.add_space(14.0);
            ui.spacing_mut().item_spacing.x = 6.0;
            self.bar_actions(ui, ctx, st);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon::button(ui, Ph::X, 20.0, "Close (Esc)").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ui.add_space(12.0);
                ui.label(
                    RichText::new(util::local_time(c"%H:%M"))
                        .monospace()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
            });
        });
    }

    /// Ao lado da logo, so icones: ligar/desligar (mostra o estado), salvar
    /// clipe e print. O nome, o estado e o atalho ficam na dica.
    fn bar_actions(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, st: &Status) {
        let on = st.running();
        // O systemd ja diz `active` antes da primeira imagem chegar: ligando.
        let starting = !on && matches!(st.state.as_str(), "active" | "activating" | "reloading");
        let outdated = on && (!st.unit_ok || self.saved.version != VERSION);
        let (color, title) = status_line(st, &self.saved);
        let detail = self.status_detail(st, on, outdated);
        let can = st.loaded && self.capturing.is_none() && !self.busy;

        // Estado + ligar/desligar.
        let (glyph, fill, fg, action) = if outdated {
            (Ph::ArrowClockwise, false, theme::ACCENT, "Click to update.")
        } else if on || starting {
            (Ph::Record, true, color, "Click to turn off.")
        } else {
            (Ph::Power, false, theme::TEXT, "Click to turn on.")
        };
        let mut tip = title.clone();
        if !detail.is_empty() {
            tip = format!("{tip}\n{detail}");
        }
        if can {
            tip = format!("{tip}\n\n{action}");
        }
        let pulse = if on && !outdated {
            let t = ui.input(|i| i.time) as f32;
            ctx.request_repaint_after(Duration::from_millis(33));
            0.7 + 0.3 * (t * 3.0).sin().abs()
        } else {
            1.0
        };
        let resp = bar_button(
            ui,
            glyph,
            fill,
            fg.gamma_multiply(pulse),
            alpha(color, if on && !outdated { 40 } else { 0 }),
            can,
            self.busy,
            &tip,
        );
        if resp.clicked() {
            if outdated || !(on || starting) {
                self.apply(ctx);
            } else {
                self.stop_replay(ctx);
            }
        }

        // Salvar clipe e print: so com o replay ligado.
        let off = "Turn the replay on first";
        let save_tip = match self.saved.key.as_str() {
            "" => "Save clip".to_string(),
            k => format!("Save clip ({})", keys::pretty(k)),
        };
        let resp = bar_button(
            ui,
            Ph::FloppyDisk,
            false,
            Color32::WHITE,
            theme::ACCENT,
            on,
            false,
            if on { &save_tip } else { off },
        );
        if resp.clicked() {
            self.save_clip(ctx);
        }
        let print_tip = match self.saved.print_key.as_str() {
            "" => "Screenshot".to_string(),
            k => format!("Screenshot ({})", keys::pretty(k)),
        };
        let resp = bar_button(
            ui,
            Ph::Camera,
            false,
            Color32::WHITE,
            Color32::TRANSPARENT,
            on,
            false,
            if on { &print_tip } else { off },
        );
        if resp.clicked() {
            self.print(ctx);
        }
    }

    fn status_detail(&self, st: &Status, on: bool, outdated: bool) -> String {
        if !st.loaded {
            String::new()
        } else if outdated {
            "The running service is from another version.".into()
        } else if on {
            let codec = CODECS
                .iter()
                .find(|c| c.0 == self.saved.codec)
                .map(|c| c.1)
                .unwrap_or_default();
            format!(
                "Last {} s  ·  {}×{}  ·  {} FPS  ·  {codec}",
                st.get("seconds"),
                st.get("width"),
                st.get("height"),
                st.get("fps"),
            )
        } else if st.state == "failed" {
            st.last_error
                .clone()
                .unwrap_or_else(|| "The replay stopped with an error.".into())
        } else if matches!(st.state.as_str(), "active" | "activating" | "reloading") {
            "Starting capture…".into()
        } else {
            "Turn it on to record in the background and save clips.".into()
        }
    }

    /// Abas no alto do cartao do lado.
    fn tabs(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let r = Rect::from_min_size(rect.min, vec2(rect.width(), TITLE_H));
        let bar = r.shrink2(vec2(12.0, 9.0));
        ui.painter().rect_filled(bar, 10.0, theme::BG_DARK);
        let n = Panel::ALL.len() as f32;
        let (inset, sep) = (4.0, 4.0);
        let tw = (bar.width() - 2.0 * inset - (n - 1.0) * sep) / n;
        let mut chosen = None;
        for (i, panel) in Panel::ALL.into_iter().enumerate() {
            let t = Rect::from_min_size(
                pos2(
                    bar.left() + inset + i as f32 * (tw + sep),
                    bar.top() + inset,
                ),
                vec2(tw, bar.height() - 2.0 * inset),
            );
            let resp = ui.interact(t, ui.id().with(("aba", i)), egui::Sense::click());
            resp.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    true,
                    self.panel == panel,
                    panel.title(),
                )
            });
            let sel = self.panel == panel;
            let p = ui.painter();
            if sel {
                p.rect_filled(t, 7.0, theme::BAR_LIGHT);
            } else if resp.hovered() {
                p.rect_filled(t, 7.0, alpha(theme::BAR, 160));
            }
            let fg = if sel {
                Color32::WHITE
            } else if resp.hovered() {
                theme::TEXT
            } else {
                theme::TEXT_DIM
            };
            let galley = p.layout_no_wrap(panel.title().into(), theme::text(13.0), fg);
            let gap = 7.0;
            let iw = 15.0;
            let total = iw + gap + galley.size().x;
            let x0 = t.center().x - total / 2.0;
            icon::paint(
                p,
                Rect::from_center_size(pos2(x0 + iw / 2.0, t.center().y), vec2(iw, iw)),
                panel.icon(),
                false,
                if sel { theme::ACCENT } else { fg },
            );
            p.galley(
                pos2(x0 + iw + gap, t.center().y - galley.size().y / 2.0),
                galley,
                fg,
            );
            if resp.clicked() {
                chosen = Some(panel);
            }
        }
        if let Some(p) = chosen {
            self.open_panel(p);
        }
    }

    fn side_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, st: &Status, rect: Rect) {
        let panel = self.panel;
        self.tabs(ui, rect);
        let foot_h = self.foot_h();
        let foot = foot_h > 0.0;
        let body = Rect::from_min_max(
            pos2(rect.left(), rect.top() + TITLE_H),
            pos2(rect.right(), rect.bottom() - foot_h - 8.0),
        );
        card_body(ui, body, panel.id(), false, |ui| match panel {
            Panel::Replay => self.replay_panel(ui, st),
            Panel::Gallery => match self.gallery.ui(ui, &self.saved.dir, self.viewer.current()) {
                gallery::Event::None => {}
                gallery::Event::OpenedOutside => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close)
                }
                gallery::Event::Show(path, video) => self.viewer.show(ctx, &path, video, true),
            },
            Panel::Settings => self.settings_panel(ui),
        });
        if foot {
            let r = Rect::from_min_max(pos2(rect.left(), rect.bottom() - foot_h), rect.max);
            ui.painter()
                .hline(r.x_range(), r.top(), Stroke::new(1.0, theme::BORDER));
            ui.scope_builder(
                egui::UiBuilder::new().max_rect(r.shrink2(vec2(16.0, 10.0))),
                |ui| self.actions(ui, ctx),
            );
        }
    }

    /// Pe do cartao: aplicar ou descartar o que mudou.
    fn actions(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let dirty = self.dirty();
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let can = dirty && !self.busy && self.capturing.is_none();
            if ui
                .add_enabled_ui(can, |ui| icon::text_button(ui, Ph::Check, "Apply", true))
                .inner
                .clicked()
            {
                self.apply(ctx);
            }
            if dirty
                && ui
                    .add_enabled(
                        !self.busy,
                        egui::Button::new("Discard")
                            .corner_radius(8)
                            .min_size(vec2(0.0, 30.0)),
                    )
                    .clicked()
            {
                self.discard();
            }
            if self.busy {
                ui.spinner();
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let (dot, text) = if dirty {
                    (theme::ACCENT, "Unapplied changes")
                } else {
                    (theme::TEXT_DIM, "All applied")
                };
                let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), egui::Sense::hover());
                ui.painter().circle_filled(r.center(), 3.5, dot);
                ui.label(RichText::new(text).size(12.5).color(theme::TEXT_DIM));
            });
        });
    }

    /// Volta as opcoes para o que esta salvo.
    fn discard(&mut self) {
        self.cfg = self.saved.clone();
        self.dir_text = self.saved.dir.display().to_string();
        self.capturing = None;
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(Confirm::Uninstall) = self.confirm else {
            return;
        };
        let esc = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let mut ok = false;
        let mut cancel = esc;
        egui::Modal::new(egui::Id::new("desligar")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(
                RichText::new("Turn everything off?")
                    .size(16.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new("Stops the replay, removes it from login and deletes the shortcuts.")
                    .color(theme::TEXT_DIM),
            );
            ui.add_space(14.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ok = icon::text_button(ui, Ph::Power, "Turn off", true).clicked();
                cancel |= ui
                    .add(
                        egui::Button::new("Cancel")
                            .corner_radius(8)
                            .min_size(vec2(0.0, 30.0)),
                    )
                    .clicked();
            });
        });
        if ok {
            self.confirm = None;
            self.uninstall(ctx);
        } else if cancel {
            self.confirm = None;
        }
    }
}

/// Botao redondo so com o icone, para a barra de cima. `bg` transparente =
/// fundo so no hover.
#[allow(clippy::too_many_arguments)]
fn bar_button(
    ui: &mut egui::Ui,
    glyph: Ph,
    fill: bool,
    fg: Color32,
    bg: Color32,
    enabled: bool,
    busy: bool,
    tip: &str,
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (r, resp) = ui.allocate_exact_size(vec2(BAR_BTN, BAR_BTN), sense);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, tip));
    let hot = enabled && resp.hovered();
    let down = enabled && resp.is_pointer_button_down_on();
    let p = ui.painter();
    let base = if bg == Color32::TRANSPARENT || !enabled {
        if hot {
            theme::BAR_LIGHT
        } else {
            alpha(theme::BAR, 200)
        }
    } else if down {
        bg.gamma_multiply(0.8)
    } else if hot && bg.a() < 255 {
        bg.gamma_multiply(1.6)
    } else if hot {
        bg
    } else {
        bg.gamma_multiply(0.88)
    };
    p.rect_filled(r, 10.0, base);
    if busy {
        egui::Spinner::new()
            .size(16.0)
            .color(theme::TEXT)
            .paint_at(ui, Rect::from_center_size(r.center(), vec2(16.0, 16.0)));
    } else {
        let fg = if enabled {
            fg
        } else {
            theme::TEXT_DIM.gamma_multiply(0.6)
        };
        icon::paint(
            p,
            Rect::from_center_size(r.center(), vec2(19.0, 19.0)),
            glyph,
            fill,
            fg,
        );
    }
    resp.on_hover_text(tip)
}

/// Cor e nome do estado. Laranja: gravando. Vermelho: erro.
fn status_line(st: &Status, saved: &Config) -> (Color32, String) {
    if !st.loaded {
        return (theme::TEXT_DIM, "Checking…".into());
    }
    if st.running() {
        if !st.unit_ok || saved.version != VERSION {
            return (theme::TEXT, "Out of date".into());
        }
        return (theme::ACCENT, "Recording".into());
    }
    match st.state.as_str() {
        "failed" => (ERROR, "Error".into()),
        "active" | "activating" | "reloading" => (theme::TEXT, "Starting…".into()),
        _ => (theme::TEXT_DIM, "Off".into()),
    }
}
