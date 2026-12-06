//! Player dos clipes no meio do overlay. Uma thread le o MP4 com o FFmpeg,
//! decodifica o video (convertido para RGBA, ja no tamanho da tela) e o audio
//! (todas as faixas misturadas, mandadas para o `pacat`). A janela mostra o
//! quadro da hora certa pelo relogio compartilhado.

use ffmpeg_sys_next as ff;
use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Quadros prontos guardados a frente do relogio.
const QUEUE: usize = 24;
/// Quanto de audio pode ir para o `pacat` a frente do relogio.
const AUDIO_AHEAD: f64 = 0.12;

/// Relogio do player: posicao em segundos, andando so enquanto toca.
#[derive(Clone, Copy)]
struct Clock {
    pos: f64,
    since: Option<Instant>,
}

impl Clock {
    fn now(&self) -> f64 {
        self.pos + self.since.map_or(0.0, |t| t.elapsed().as_secs_f64())
    }
}

struct Shared {
    clock: Mutex<Clock>,
    stop: AtomicBool,
    muted: AtomicBool,
}

impl Shared {
    fn now(&self) -> f64 {
        self.clock.lock().unwrap().now()
    }

    /// Tocando (o relogio andando).
    fn running(&self) -> bool {
        self.clock.lock().unwrap().since.is_some()
    }
}

pub struct Frame {
    pub pts: f64,
    pub image: egui::ColorImage,
}

enum Msg {
    Info { duration: f64 },
    Frame(Frame),
    End,
    Error(String),
}

/// Um clipe aberto. Trocar de posicao (`seek`) reinicia a thread.
pub struct Player {
    path: PathBuf,
    max: [usize; 2],
    shared: Arc<Shared>,
    rx: Receiver<Msg>,
    pending: VecDeque<Frame>,
    tex: Option<egui::TextureHandle>,
    /// Quer tocar (o relogio so anda depois do primeiro quadro).
    want_play: bool,
    shown: bool,
    pub duration: f64,
    ended: bool,
    pub error: Option<String>,
}

impl Player {
    pub fn open(path: &Path, max: [usize; 2], play: bool, muted: bool) -> Self {
        Self::start(path, max, 0.0, play, muted, 0.0)
    }

    fn start(
        path: &Path,
        max: [usize; 2],
        at: f64,
        play: bool,
        muted: bool,
        duration: f64,
    ) -> Self {
        let shared = Arc::new(Shared {
            clock: Mutex::new(Clock {
                pos: at,
                since: None,
            }),
            stop: AtomicBool::new(false),
            muted: AtomicBool::new(muted),
        });
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        {
            let (shared, path) = (shared.clone(), path.to_path_buf());
            std::thread::spawn(move || {
                if let Err(e) = decode(&path, max, at, &shared, &tx) {
                    let _ = tx.send(Msg::Error(e));
                }
            });
        }
        Self {
            path: path.to_path_buf(),
            max,
            shared,
            rx,
            pending: VecDeque::new(),
            tex: None,
            want_play: play,
            shown: false,
            duration,
            ended: false,
            error: None,
        }
    }

    pub fn position(&self) -> f64 {
        self.shared.now().min(self.duration.max(0.0))
    }

    pub fn playing(&self) -> bool {
        self.want_play
    }

    pub fn muted(&self) -> bool {
        self.shared.muted.load(Ordering::Relaxed)
    }

    pub fn set_muted(&mut self, m: bool) {
        self.shared.muted.store(m, Ordering::Relaxed);
    }

    pub fn toggle(&mut self) {
        if self.want_play {
            self.want_play = false;
            let mut c = self.shared.clock.lock().unwrap();
            *c = Clock {
                pos: c.now(),
                since: None,
            };
        } else if self.ended && self.pending.is_empty() {
            // No fim: toca de novo do comeco.
            self.seek(0.0, true);
        } else {
            self.want_play = true;
            if self.shown {
                let mut c = self.shared.clock.lock().unwrap();
                c.since = Some(Instant::now());
            }
        }
    }

    pub fn seek(&mut self, to: f64, play: bool) {
        let to = to.clamp(0.0, (self.duration - 0.05).max(0.0));
        let muted = self.muted();
        let duration = self.duration;
        let tex = self.tex.take();
        *self = Self::start(&self.path.clone(), self.max, to, play, muted, duration);
        // Mantem o quadro atual ate chegar o novo.
        self.tex = tex;
    }

    /// Recebe o que a thread mandou e devolve a textura do quadro da hora.
    pub fn frame(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        // So puxa ate encher a fila: o resto fica no canal, que segura a
        // thread (senao, pausado, ela decodificaria o clipe inteiro).
        while self.pending.len() < QUEUE {
            let Ok(msg) = self.rx.try_recv() else { break };
            match msg {
                Msg::Info { duration } => self.duration = duration,
                Msg::Frame(f) => self.pending.push_back(f),
                Msg::End => self.ended = true,
                Msg::Error(e) => self.error = Some(e),
            }
        }
        let now = self.shared.now();
        let mut next = None;
        if !self.shown {
            // O primeiro quadro aparece logo (e so entao o relogio comeca).
            next = self.pending.pop_front();
            if next.is_some() {
                self.shown = true;
                if self.want_play {
                    self.shared.clock.lock().unwrap().since = Some(Instant::now());
                }
            }
        }
        while self.pending.front().is_some_and(|f| f.pts <= now) {
            next = self.pending.pop_front();
        }
        if let Some(f) = next {
            match &mut self.tex {
                Some(t) => t.set(f.image, egui::TextureOptions::LINEAR),
                None => {
                    self.tex =
                        Some(ctx.load_texture("clipe", f.image, egui::TextureOptions::LINEAR))
                }
            }
        }
        // Acabou sem nenhum quadro: o decodificador nao conseguiu ler o video.
        if self.ended && !self.shown && self.pending.is_empty() && self.error.is_none() {
            self.error = Some("no video frames could be decoded".into());
        }
        // Acabou: para no fim.
        if self.ended && self.pending.is_empty() && self.want_play && now >= self.duration - 0.02 {
            self.want_play = false;
            *self.shared.clock.lock().unwrap() = Clock {
                pos: self.duration,
                since: None,
            };
        }
        if self.want_play {
            ctx.request_repaint();
        } else if !self.shown && self.error.is_none() {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
        self.tex.clone()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

/// O primeiro quadro de um clipe, para a miniatura da galeria.
pub fn thumbnail(path: &Path, max_w: usize) -> Option<egui::ColorImage> {
    let shared = Shared {
        clock: Mutex::new(Clock {
            pos: 0.0,
            since: None,
        }),
        stop: AtomicBool::new(false),
        muted: AtomicBool::new(true),
    };
    let (tx, rx) = mpsc::sync_channel(2);
    let _ = decode_first(path, [max_w, max_w], &shared, &tx);
    rx.try_iter().find_map(|m| match m {
        Msg::Frame(f) => Some(f.image),
        _ => None,
    })
}

fn err_string(code: i32) -> String {
    let mut buf = [0 as std::ffi::c_char; 128];
    // SAFETY: buffer do tamanho informado.
    unsafe {
        ff::av_strerror(code, buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

pub(super) fn check(code: i32, what: &str) -> Result<i32, String> {
    if code < 0 {
        Err(format!("{what}: {}", err_string(code)))
    } else {
        Ok(code)
    }
}

/// Arquivo aberto e um decodificador por faixa usada; libera tudo no fim.
struct Input {
    fmt: *mut ff::AVFormatContext,
    video: Option<(i32, *mut ff::AVCodecContext, f64)>,
    audio: Vec<(i32, *mut ff::AVCodecContext, f64)>,
    pkt: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: ponteiros criados pelo FFmpeg em `Input::open`.
        unsafe {
            if let Some((_, mut c, _)) = self.video.take() {
                ff::avcodec_free_context(&mut c);
            }
            for (_, mut c, _) in self.audio.drain(..) {
                ff::avcodec_free_context(&mut c);
            }
            ff::av_packet_free(&mut self.pkt);
            ff::av_frame_free(&mut self.frame);
            ff::avformat_close_input(&mut self.fmt);
        }
    }
}

impl Input {
    /// `with_audio = false` e a miniatura: uma thread so de decodificacao,
    /// porque a galeria abre varias de uma vez.
    unsafe fn open(path: &Path, with_audio: bool) -> Result<Self, String> {
        ff::av_log_set_level(ff::AV_LOG_ERROR);
        let cpath = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        let mut fmt = std::ptr::null_mut();
        check(
            ff::avformat_open_input(
                &mut fmt,
                cpath.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
            ),
            "open the clip",
        )?;
        let mut input = Input {
            fmt,
            video: None,
            audio: Vec::new(),
            pkt: ff::av_packet_alloc(),
            frame: ff::av_frame_alloc(),
        };
        check(
            ff::avformat_find_stream_info(fmt, std::ptr::null_mut()),
            "read the clip",
        )?;
        for i in 0..(*fmt).nb_streams as usize {
            let st = *(*fmt).streams.add(i);
            let par = (*st).codecpar;
            let kind = (*par).codec_type;
            let is_video = kind == ff::AVMediaType::AVMEDIA_TYPE_VIDEO;
            let is_audio = kind == ff::AVMediaType::AVMEDIA_TYPE_AUDIO;
            if !(is_video && input.video.is_none() || is_audio && with_audio) {
                continue;
            }
            let codec = ff::avcodec_find_decoder((*par).codec_id);
            if codec.is_null() {
                continue;
            }
            let mut ctx = ff::avcodec_alloc_context3(codec);
            if ff::avcodec_parameters_to_context(ctx, par) < 0 {
                ff::avcodec_free_context(&mut ctx);
                continue;
            }
            (*ctx).thread_count = if with_audio { 0 } else { 1 };
            if ff::avcodec_open2(ctx, codec, std::ptr::null_mut()) < 0 {
                ff::avcodec_free_context(&mut ctx);
                continue;
            }
            let tb = (*st).time_base;
            let tb = tb.num as f64 / tb.den.max(1) as f64;
            if is_video {
                input.video = Some((i as i32, ctx, tb));
            } else {
                input.audio.push((i as i32, ctx, tb));
            }
        }
        if input.video.is_none() {
            return Err("the clip has no video".into());
        }
        Ok(input)
    }

    unsafe fn duration(&self) -> f64 {
        let d = (*self.fmt).duration;
        if d > 0 {
            d as f64 / ff::AV_TIME_BASE as f64
        } else {
            0.0
        }
    }

    fn frame_time(&self, tb: f64) -> f64 {
        // SAFETY: `frame` vem de av_frame_alloc e acabou de ser preenchido.
        let ts = unsafe { (*self.frame).best_effort_timestamp };
        if ts == ff::AV_NOPTS_VALUE {
            0.0
        } else {
            ts as f64 * tb
        }
    }
}

/// Saida de audio: o `pacat` tocando s16 estereo.
struct AudioOut {
    /// O `pacat`, aberto so quando o audio comeca a tocar (parado, o clipe
    /// nao aparece no mixer nem faz barulho).
    sink: Option<(Child, ChildStdin)>,
    rate: u32,
    /// Segundos ja mandados, a partir de `start`.
    written: f64,
    start: f64,
    fifos: Vec<VecDeque<(f32, f32)>>,
    /// Ja misturado, esperando a vez de ir para o `pacat`.
    ready: VecDeque<(f32, f32)>,
}

impl AudioOut {
    fn new(rate: u32, tracks: usize, start: f64) -> Self {
        Self {
            sink: None,
            rate,
            written: 0.0,
            start,
            fifos: vec![VecDeque::new(); tracks],
            ready: VecDeque::new(),
        }
    }

    fn spawn(rate: u32) -> Option<(Child, ChildStdin)> {
        let mut child = Command::new("pacat")
            .args([
                "--playback",
                "--raw",
                "--format=s16le",
                &format!("--rate={rate}"),
                "--channels=2",
                "--latency-msec=40",
                "--client-name=clipr",
                "--stream-name=clip",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        Some((child, stdin))
    }

    /// Mistura o que todas as faixas ja tem (ou tudo, no fim) e manda so o
    /// que cabe a frente do relogio; o resto espera em `ready`. Nunca
    /// bloqueia: quem segura a leitura e a fila de quadros. Devolve `false`
    /// se o `pacat` morreu.
    fn flush(&mut self, shared: &Shared, all: bool) -> bool {
        let n = if all {
            self.fifos.iter().map(VecDeque::len).max().unwrap_or(0)
        } else {
            self.fifos.iter().map(VecDeque::len).min().unwrap_or(0)
        };
        for _ in 0..n {
            let (mut l, mut r) = (0.0f32, 0.0f32);
            for f in &mut self.fifos {
                if let Some((a, b)) = f.pop_front() {
                    l += a;
                    r += b;
                }
            }
            self.ready.push_back((l, r));
        }
        if !shared.running() {
            return true;
        }
        let room = shared.now() + AUDIO_AHEAD - (self.start + self.written);
        let count = ((room.max(0.0) * self.rate as f64) as usize).min(self.ready.len());
        if count == 0 {
            return true;
        }
        let muted = shared.muted.load(Ordering::Relaxed);
        let mut bytes = Vec::with_capacity(count * 4);
        for (l, r) in self.ready.drain(..count) {
            for v in [l, r] {
                let v = if muted { 0.0 } else { v.clamp(-1.0, 1.0) };
                bytes.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
            }
        }
        if self.sink.is_none() {
            self.sink = Self::spawn(self.rate);
        }
        let Some((_, stdin)) = &mut self.sink else {
            return false;
        };
        if stdin.write_all(&bytes).is_err() {
            return false;
        }
        self.written += count as f64 / self.rate as f64;
        true
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        if let Some((mut child, _)) = self.sink.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Amostras de um quadro de audio como pares (esquerda, direita).
unsafe fn audio_samples(frame: *const ff::AVFrame) -> Vec<(f32, f32)> {
    let f = &*frame;
    let n = f.nb_samples.max(0) as usize;
    let ch = f.ch_layout.nb_channels.max(1) as usize;
    let fmt = f.format;
    let get = |c: usize, i: usize| -> f32 {
        let c = c.min(ch - 1);
        if fmt == ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32 {
            *(*f.extended_data.add(c) as *const f32).add(i)
        } else if fmt == ff::AVSampleFormat::AV_SAMPLE_FMT_FLT as i32 {
            *(f.data[0] as *const f32).add(i * ch + c)
        } else if fmt == ff::AVSampleFormat::AV_SAMPLE_FMT_S16P as i32 {
            *(*f.extended_data.add(c) as *const i16).add(i) as f32 / 32768.0
        } else if fmt == ff::AVSampleFormat::AV_SAMPLE_FMT_S16 as i32 {
            *(f.data[0] as *const i16).add(i * ch + c) as f32 / 32768.0
        } else {
            0.0
        }
    };
    (0..n).map(|i| (get(0, i), get(1, i))).collect()
}

/// Converte o quadro (YUV 4:2:0 ou NV12, BT.709) para RGBA cabendo em `max`.
/// Usa tabelas inteiras e divide as linhas entre os nucleos: precisa caber
/// em poucos milissegundos por quadro.
unsafe fn to_rgba(frame: *const ff::AVFrame, max: [usize; 2]) -> Option<egui::ColorImage> {
    use ff::AVPixelFormat::*;
    let f = &*frame;
    let (w, h) = (f.width as usize, f.height as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let fmt = f.format;
    let planar = fmt == AV_PIX_FMT_YUV420P as i32 || fmt == AV_PIX_FMT_YUVJ420P as i32;
    let nv12 = fmt == AV_PIX_FMT_NV12 as i32;
    if !planar && !nv12 {
        return None;
    }
    let full =
        fmt == AV_PIX_FMT_YUVJ420P as i32 || f.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG;
    let k = (max[0] as f32 / w as f32)
        .min(max[1] as f32 / h as f32)
        .min(1.0);
    let ow = ((w as f32 * k) as usize).max(1);
    let oh = ((h as f32 * k) as usize).max(1);

    // Tabelas em ponto fixo (x1024) do BT.709.
    let (ys, cs) = if full { (1.0, 1.0) } else { (1.164, 1.138) };
    let y0 = if full { 0.0 } else { 16.0 };
    let fx = |v: f32| (v * 1024.0).round() as i32;
    let lut = |g: &dyn Fn(f32) -> f32| -> [i32; 256] { std::array::from_fn(|i| fx(g(i as f32))) };
    let t = [
        lut(&|i| (i - y0) * ys),
        lut(&|i| 1.5748 * (i - 128.0) * cs),  // V -> R
        lut(&|i| -0.1873 * (i - 128.0) * cs), // U -> G
        lut(&|i| -0.4681 * (i - 128.0) * cs), // V -> G
        lut(&|i| 1.8556 * (i - 128.0) * cs),  // U -> B
    ];
    let xs: Vec<usize> = (0..ow).map(|ox| (ox * w / ow).min(w - 1)).collect();
    let mut px = vec![egui::Color32::BLACK; ow * oh];

    // Ponteiros como numeros, para irem para as threads.
    let planes = [
        (f.data[0] as usize, f.linesize[0] as isize),
        (f.data[1] as usize, f.linesize[1] as isize),
        (f.data[2] as usize, f.linesize[2] as isize),
    ];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let rows = oh.div_ceil(threads).max(1);
    let (t, xs) = (&t, &xs);
    std::thread::scope(|s| {
        for (ci, chunk) in px.chunks_mut(rows * ow).enumerate() {
            s.spawn(move || {
                let clamp = |v: i32| (v >> 10).clamp(0, 255) as u8;
                for (r, line) in chunk.chunks_mut(ow).enumerate() {
                    let oy = ci * rows + r;
                    let sy = (oy * h / oh).min(h - 1) as isize;
                    // SAFETY: linhas e colunas dentro do quadro decodificado.
                    let yrow = (planes[0].0 as *const u8).offset(sy * planes[0].1);
                    let urow = (planes[1].0 as *const u8).offset((sy / 2) * planes[1].1);
                    let vrow = (planes[2].0 as *const u8).offset((sy / 2) * planes[2].1);
                    for (o, &sx) in line.iter_mut().zip(xs) {
                        let yv = *yrow.add(sx) as usize;
                        let (u, v) = if nv12 {
                            let p = urow.add((sx / 2) * 2);
                            (*p as usize, *p.add(1) as usize)
                        } else {
                            (*urow.add(sx / 2) as usize, *vrow.add(sx / 2) as usize)
                        };
                        let y = t[0][yv];
                        *o = egui::Color32::from_rgb(
                            clamp(y + t[1][v]),
                            clamp(y + t[2][u] + t[3][v]),
                            clamp(y + t[4][u]),
                        );
                    }
                }
            });
        }
    });
    Some(egui::ColorImage::new([ow, oh], px))
}

/// Manda para a janela, esperando vaga (ou desistindo se pediram para parar).
fn send(tx: &SyncSender<Msg>, shared: &Shared, mut msg: Msg) -> bool {
    loop {
        match tx.try_send(msg) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(m)) => {
                if shared.stop.load(Ordering::Relaxed) {
                    return false;
                }
                msg = m;
                std::thread::sleep(Duration::from_millis(4));
            }
        }
    }
}

fn decode_first(
    path: &Path,
    max: [usize; 2],
    shared: &Shared,
    tx: &SyncSender<Msg>,
) -> Result<(), String> {
    // SAFETY: so usa o que `Input::open` criou.
    unsafe {
        let input = Input::open(path, false)?;
        let (vi, vctx, _) = input.video.unwrap();
        while ff::av_read_frame(input.fmt, input.pkt) >= 0 {
            let ok = (*input.pkt).stream_index == vi;
            if ok && ff::avcodec_send_packet(vctx, input.pkt) >= 0 {
                ff::av_packet_unref(input.pkt);
                if ff::avcodec_receive_frame(vctx, input.frame) >= 0 {
                    if let Some(image) = to_rgba(input.frame, max) {
                        send(tx, shared, Msg::Frame(Frame { pts: 0.0, image }));
                    }
                    return Ok(());
                }
            } else {
                ff::av_packet_unref(input.pkt);
            }
        }
        Ok(())
    }
}

fn decode(
    path: &Path,
    max: [usize; 2],
    at: f64,
    shared: &Shared,
    tx: &SyncSender<Msg>,
) -> Result<(), String> {
    // SAFETY: so usa o que `Input::open` criou, na ordem que o FFmpeg pede.
    unsafe {
        let input = Input::open(path, true)?;
        if !send(
            tx,
            shared,
            Msg::Info {
                duration: input.duration(),
            },
        ) {
            return Ok(());
        }
        if at > 0.0 {
            let ts = (at * ff::AV_TIME_BASE as f64) as i64;
            ff::av_seek_frame(input.fmt, -1, ts, ff::AVSEEK_FLAG_BACKWARD);
        }
        let (vi, vctx, vtb) = input.video.unwrap();
        let rate = input
            .audio
            .first()
            .map(|(_, c, _)| (**c).sample_rate as u32)
            .unwrap_or(0);
        // So mistura as faixas com a mesma taxa da primeira.
        let tracks: Vec<usize> = (0..input.audio.len())
            .filter(|&k| (*input.audio[k].1).sample_rate as u32 == rate)
            .collect();
        let mut out = (rate > 0).then(|| AudioOut::new(rate, tracks.len(), at));
        let mut last_video: Option<Frame> = None;

        let handle_video = |input: &Input, last: &mut Option<Frame>| -> bool {
            let pts = input.frame_time(vtb);
            let Some(image) = to_rgba(input.frame, max) else {
                // Formato de pixel que o conversor nao conhece (ex. 10 bits).
                let _ = send(
                    tx,
                    shared,
                    Msg::Error("unsupported video format".to_string()),
                );
                return false;
            };
            let f = Frame { pts, image };
            if pts + 0.001 < at {
                // Antes do ponto pedido: guarda so o ultimo.
                *last = Some(f);
                return true;
            }
            if let Some(prev) = last.take() {
                if pts > at + 0.001 {
                    let prev = Frame {
                        pts: at,
                        image: prev.image,
                    };
                    if !send(tx, shared, Msg::Frame(prev)) {
                        return false;
                    }
                }
            }
            send(tx, shared, Msg::Frame(f))
        };

        let mut eof = false;
        while !eof {
            if shared.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let r = ff::av_read_frame(input.fmt, input.pkt);
            let send_pkt = if r < 0 {
                eof = true;
                std::ptr::null()
            } else {
                input.pkt as *const _
            };
            let idx = if r < 0 { -1 } else { (*input.pkt).stream_index };
            // Video.
            if (eof || idx == vi) && (ff::avcodec_send_packet(vctx, send_pkt) >= 0 || eof) {
                while ff::avcodec_receive_frame(vctx, input.frame) >= 0 {
                    if !handle_video(&input, &mut last_video) {
                        return Ok(());
                    }
                }
            }
            // Audio.
            for (k, &(ai, actx, atb)) in input.audio.iter().enumerate() {
                if !(eof || idx == ai) {
                    continue;
                }
                let Some(slot) = tracks.iter().position(|&t| t == k) else {
                    continue;
                };
                if ff::avcodec_send_packet(actx, send_pkt) < 0 && !eof {
                    continue;
                }
                while ff::avcodec_receive_frame(actx, input.frame) >= 0 {
                    let t = input.frame_time(atb);
                    let n = (*input.frame).nb_samples as f64 / rate.max(1) as f64;
                    if t + n < at {
                        continue;
                    }
                    let mut s = audio_samples(input.frame);
                    if t < at {
                        let skip = ((at - t) * rate as f64) as usize;
                        s.drain(..skip.min(s.len()));
                    }
                    if let Some(o) = &mut out {
                        o.fifos[slot].extend(s);
                    }
                }
            }
            if !eof {
                ff::av_packet_unref(input.pkt);
            }
            if let Some(o) = &mut out {
                if !o.flush(shared, eof) {
                    out = None;
                }
            }
        }
        if let Some(f) = last_video.take() {
            send(
                tx,
                shared,
                Msg::Frame(Frame {
                    pts: at,
                    image: f.image,
                }),
            );
        }
        send(tx, shared, Msg::End);
        // Manda o resto do audio no ritmo do relogio e deixa tocar antes de
        // fechar o `pacat`. Parado (pausa ou fim do clipe) sem nada a mandar,
        // fecha logo: senao o `pacat` ficaria aberto ate trocar de clipe.
        let mut idle: Option<Instant> = None;
        while let Some(o) = &mut out {
            if shared.stop.load(Ordering::Relaxed) || !o.flush(shared, true) {
                break;
            }
            if o.ready.is_empty() {
                if shared.now() > o.start + o.written + 0.1 {
                    break;
                }
                if shared.running() {
                    idle = None;
                } else if idle.get_or_insert_with(Instant::now).elapsed()
                    > Duration::from_millis(300)
                {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
