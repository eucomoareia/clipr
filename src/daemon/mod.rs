//! O servico do replay (`clipr daemon`): grava a tela e o audio o tempo todo,
//! guarda os ultimos segundos ja codificados e atende o socket.
//!
//! Tudo que mexe com a GPU roda numa thread so (a do loop do PipeWire):
//!   GNOME (dmabuf) -> OpenGL (NV12) -> CUDA -> NVENC -> buffer de replay
//! O socket roda em outras threads e so toca no buffer (com Mutex) ou pede
//! coisas ao loop por um canal.

mod audio;
mod cuda;
mod encoder;
mod gpu;
mod replay;
mod screencast;
mod video;

use crate::config::Config;
use crate::{ipc, monitors, util};
use cuda::{CuGraphicsResource, Cuda};
use encoder::{AudioEncoder, VideoEncoder};
use gpu::Gpu;
use pipewire as pw;
use replay::{Replay, VIDEO};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Pedidos do socket para o loop.
enum Command {
    Print(mpsc::Sender<Result<PathBuf, String>>),
    Reload,
    Fail(String),
}

/// O que o socket mostra no `status`.
#[derive(Default, Clone)]
struct Stats {
    monitor: String,
    width: i32,
    height: i32,
    fps: u32,
    encoder: String,
    capture: String,
}

pub struct Engine {
    pub cfg: Config,
    pub gpu: Gpu,
    cuda: Cuda,
    encoder: Option<VideoEncoder>,
    planes: [CuGraphicsResource; 2],
    t0: Instant,
    next_frame: Option<i64>,
    sources: Vec<audio::Source>,
    tracks: Vec<audio::Track>,
    replay: Arc<Mutex<Replay>>,
    stats: Arc<Mutex<Stats>>,
    error: Option<String>,
    mainloop: pw::main_loop::MainLoopRc,
    scratch: Vec<encoder::Packet>,
}

impl Engine {
    /// Erro fatal: para o loop; o servico sai e o systemd liga de novo.
    pub fn fail(&mut self, e: String) {
        if self.error.is_none() {
            eprintln!("error: {e}");
            self.error = Some(e);
        }
        self.mainloop.quit();
    }

    /// O GNOME combinou o formato: prepara texturas e encoder.
    fn on_format(&mut self, neg: video::Negotiated) -> Result<(), String> {
        if self.encoder.is_some() {
            if (neg.width, neg.height) != (self.gpu.width, self.gpu.height) {
                return Err("the monitor resolution changed; restarting the replay".into());
            }
            return Ok(());
        }
        self.gpu.resize(neg.width, neg.height);
        let enc = VideoEncoder::new(
            &self.cfg.codec,
            &self.cfg.quality,
            self.gpu.enc_width,
            self.gpu.enc_height,
            self.cfg.fps,
        )?;
        let (y, uv) = (self.gpu.y, self.gpu.uv);
        let cuda = &self.cuda;
        self.planes = cuda.with_ctx(enc.cuda_ctx, || {
            Ok([
                cuda.register_texture(y.0.get())?,
                cuda.register_texture(uv.0.get())?,
            ])
        })?;
        let mut streams = vec![enc.params.clone()];
        streams.extend(self.tracks.iter().map(|t| t.encoder.params.clone()));
        self.replay.lock().unwrap().streams = streams;
        {
            let mut st = self.stats.lock().unwrap();
            st.width = self.gpu.enc_width;
            st.height = self.gpu.enc_height;
            st.encoder = enc.name.clone();
            st.capture = if neg.modifier.is_some() {
                "dmabuf".into()
            } else {
                "memory".into()
            };
        }
        self.encoder = Some(enc);
        Ok(())
    }

    /// Chamado pelo timer: codifica o quadro da vez e o audio pendente.
    fn tick(&mut self) {
        if let Err(e) = self.tick_inner() {
            self.fail(e);
        }
    }

    fn tick_inner(&mut self) -> Result<(), String> {
        let Some(enc) = self.encoder.as_mut() else {
            return Ok(());
        };
        if !self.gpu.has_frame {
            return Ok(());
        }
        let now = self.t0.elapsed().as_secs_f64();
        let fps = self.cfg.fps as f64;
        let target = (now * fps).floor() as i64;
        let next = self.next_frame.get_or_insert(target);
        // Atrasou varios quadros (maquina ocupada): pula em vez de acumular.
        if target - *next > 3 {
            *next = target;
        }
        self.scratch.clear();
        if *next <= target {
            enc.encode(&self.cuda, &mut self.planes, *next, &mut self.scratch)?;
            *next += 1;
        }
        let mut audio_pkts = Vec::new();
        for t in &mut self.tracks {
            for (time, p) in t.produce(now, &self.sources)? {
                audio_pkts.push((t.stream, time, p));
            }
        }
        let mut r = self.replay.lock().unwrap();
        for p in self.scratch.drain(..) {
            r.push(VIDEO, p.pts as f64 / fps, p);
        }
        for (s, time, p) in audio_pkts {
            r.push(s, time, p);
        }
        Ok(())
    }

    fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Print(reply) => {
                if !self.gpu.has_frame {
                    let _ = reply.send(Err("no screen image has arrived yet".into()));
                    return;
                }
                let rgba = self.gpu.read_rgba();
                let (w, h) = (self.gpu.width as u32, self.gpu.height as u32);
                let _ = std::fs::create_dir_all(&self.cfg.dir);
                let path = match util::unique_path(&self.cfg.dir, "Print", "png") {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return;
                    }
                };
                std::thread::spawn(move || {
                    let res = write_png(&path, w, h, &rgba);
                    if res.is_err() {
                        let _ = std::fs::remove_file(&path);
                    }
                    let _ = reply.send(res.map(|()| path));
                });
            }
            Command::Reload => {
                let new = Config::load();
                let vols = [
                    (self.cfg.system_audio, new.system_volume),
                    (self.cfg.mic, new.mic_volume),
                ];
                let mut i = 0;
                for (enabled, vol) in vols {
                    if enabled {
                        if let Some(s) = self.sources.get(i) {
                            s.shared
                                .volume
                                .store(vol, std::sync::atomic::Ordering::Relaxed);
                        }
                        i += 1;
                    }
                }
            }
            Command::Fail(e) => self.fail(e),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(enc) = &self.encoder {
            let cuda = &self.cuda;
            let planes = self.planes;
            let _ = cuda.with_ctx(enc.cuda_ctx, || {
                for p in planes {
                    if !p.is_null() {
                        cuda.unregister(p);
                    }
                }
                Ok(())
            });
        }
    }
}

fn write_png(path: &std::path::Path, w: u32, h: u32, rgba: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("png.part");
    let file = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Abre o socket. Se ja tem um servico respondendo, nao rouba o lugar dele.
fn bind_socket() -> Result<UnixListener, String> {
    let path = ipc::socket_path();
    if UnixStream::connect(&path).is_ok() {
        return Err("a clipr replay is already running".into());
    }
    let _ = std::fs::remove_file(&path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))
}

struct Shared {
    replay: Arc<Mutex<Replay>>,
    stats: Arc<Mutex<Stats>>,
    levels: Vec<(&'static str, Arc<audio::Shared>)>,
    tx: pw::channel::Sender<Command>,
    dir: PathBuf,
    seconds: u32,
}

fn serve(listener: UnixListener, shared: Arc<Shared>) {
    for conn in listener.incoming().flatten() {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let _ = handle(conn, &shared);
        });
    }
}

fn handle(conn: UnixStream, sh: &Shared) -> std::io::Result<()> {
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line)?;
    let line = line.trim();
    let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
    let reply = match cmd {
        // `save 4.5`: o clipe termina 4,5 s antes de agora (o overlay aberto).
        "save" => save(sh, arg.trim().parse().unwrap_or(0.0)),
        "print" => {
            let (tx, rx) = mpsc::channel();
            if sh.tx.send(Command::Print(tx)).is_err() {
                Err("the replay is stopping".to_string())
            } else {
                rx.recv_timeout(Duration::from_secs(15))
                    .map_err(|_| "the screenshot took too long".to_string())
                    .and_then(|r| r)
                    .map(|p| p.display().to_string())
            }
        }
        "reload" => sh
            .tx
            .send(Command::Reload)
            .map(|_| String::new())
            .map_err(|_| "the replay is stopping".to_string()),
        "status" => Ok(status(sh)),
        other => Err(format!("unknown request: {other}")),
    };
    let mut w = &conn;
    match reply {
        Ok(s) => writeln!(w, "ok {s}"),
        Err(e) => writeln!(w, "erro {}", e.replace('\n', " ")),
    }
}

fn save(sh: &Shared, trim_end: f64) -> Result<String, String> {
    let clip = sh
        .replay
        .lock()
        .unwrap()
        .clip(trim_end)
        .ok_or("the replay has no video stored yet")?;
    std::fs::create_dir_all(&sh.dir).map_err(|e| format!("{}: {e}", sh.dir.display()))?;
    let path = util::unique_path(&sh.dir, "Replay", "mp4")?;
    if let Err(e) = replay::write_mp4(&clip, &path) {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path.display().to_string())
}

fn status(sh: &Shared) -> String {
    let st = sh.stats.lock().unwrap().clone();
    let (bytes, buffered) = {
        let r = sh.replay.lock().unwrap();
        (r.bytes, r.buffered())
    };
    let mut s = format!(
        "monitor={};width={};height={};fps={};seconds={};buffered={:.1};bytes={};encoder={};capture={}",
        st.monitor, st.width, st.height, st.fps, sh.seconds, buffered, bytes, st.encoder, st.capture
    );
    for (name, l) in &sh.levels {
        s.push_str(&format!(";level_{name}={:.4}", l.peak()));
    }
    s
}

/// Bloqueia SIGTERM/SIGINT antes de criar qualquer thread: assim o sinal so
/// chega pelo loop do PipeWire (signalfd) e o servico fecha direito.
fn block_stop_signals() {
    // SAFETY: so mexe na mascara de sinais desta thread (herdada pelas novas).
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
}

pub fn run() -> Result<(), String> {
    block_stop_signals();
    let cfg = Config::load();
    cfg.validate()?;
    let monitor = monitors::pick(&cfg).ok_or("no monitor connected")?;
    let listener = bind_socket()?;
    std::fs::create_dir_all(&cfg.dir).map_err(|e| format!("{}: {e}", cfg.dir.display()))?;

    let cast = screencast::ScreenCast::start(&monitor.name, cfg.cursor, Duration::from_secs(90))?;

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("pipewire: {e}"))?;
    let context =
        pw::context::ContextRc::new(&mainloop, None).map_err(|e| format!("pipewire: {e}"))?;
    let core = context
        .connect_rc(None)
        .map_err(|e| format!("couldn't connect to PipeWire: {e}"))?;

    let gpu = Gpu::new()?;
    if let Some(dev) = &gpu.drm_device {
        eprintln!("gpu: {dev}");
    }
    let cuda = Cuda::load()?;
    let t0 = Instant::now();

    // Fontes de audio e faixas do arquivo (faixa 0 e o video).
    let mut sources = Vec::new();
    let mut levels = Vec::new();
    if cfg.system_audio {
        let sh = audio::Shared::new(cfg.system_volume);
        levels.push(("system", sh.clone()));
        sources.push(audio::capture(&core, true, sh, t0)?);
    }
    if cfg.mic {
        let sh = audio::Shared::new(cfg.mic_volume);
        levels.push(("mic", sh.clone()));
        sources.push(audio::capture(&core, false, sh, t0)?);
    }
    let mut tracks = Vec::new();
    if cfg.separate_tracks && sources.len() == 2 {
        tracks.push(audio::Track::new(1, AudioEncoder::new()?, vec![0]));
        tracks.push(audio::Track::new(2, AudioEncoder::new()?, vec![1]));
    } else if !sources.is_empty() {
        tracks.push(audio::Track::new(
            1,
            AudioEncoder::new()?,
            (0..sources.len()).collect(),
        ));
    }

    let replay = Arc::new(Mutex::new(Replay::new(cfg.seconds, Vec::new())));
    let stats = Arc::new(Mutex::new(Stats {
        monitor: monitor.name.clone(),
        fps: cfg.fps,
        ..Default::default()
    }));

    let engine = Rc::new(RefCell::new(Engine {
        cfg: cfg.clone(),
        gpu,
        cuda,
        encoder: None,
        planes: [std::ptr::null_mut(); 2],
        t0,
        next_frame: None,
        sources,
        tracks,
        replay: replay.clone(),
        stats: stats.clone(),
        error: None,
        mainloop: mainloop.clone(),
        scratch: Vec::new(),
    }));

    let size_hint = (monitor.width.max(1), monitor.height.max(1));
    let video = video::connect(&core, cast.node_id, engine.clone(), size_hint)?;

    // Timer no dobro do fps, para nao perder a hora de nenhum quadro.
    let timer = mainloop.loop_().add_timer({
        let engine = engine.clone();
        move |_| engine.borrow_mut().tick()
    });
    let period = Duration::from_secs_f64(1.0 / (cfg.fps as f64 * 2.0));
    timer.update_timer(Some(Duration::from_millis(1)), Some(period));

    let (tx, rx) = pw::channel::channel::<Command>();
    let _rx = rx.attach(mainloop.loop_(), {
        let engine = engine.clone();
        move |cmd| engine.borrow_mut().command(cmd)
    });
    let quit = |ml: &pw::main_loop::MainLoopRc| {
        let ml = ml.clone();
        move || ml.quit()
    };
    let _sigterm = mainloop
        .loop_()
        .add_signal_local(pw::loop_::Signal::TERM, quit(&mainloop));
    let _sigint = mainloop
        .loop_()
        .add_signal_local(pw::loop_::Signal::INT, quit(&mainloop));

    let shared = Arc::new(Shared {
        replay,
        stats,
        levels,
        tx: tx.clone(),
        dir: cfg.dir.clone(),
        seconds: cfg.seconds,
    });
    std::thread::spawn(move || serve(listener, shared));
    {
        let (conn, session) = cast.session_handle();
        let tx = tx.clone();
        std::thread::spawn(move || {
            screencast::wait_closed(conn, session);
            let _ = tx.send(Command::Fail("GNOME ended the screen recording".into()));
        });
    }

    eprintln!(
        "replay on: monitor {}, {}s, {} fps, {} {}",
        monitor.name, cfg.seconds, cfg.fps, cfg.codec, cfg.quality
    );
    mainloop.run();

    let error = engine.borrow_mut().error.take();
    drop(timer);
    drop(video);
    drop(engine);
    drop(cast);
    let _ = std::fs::remove_file(ipc::socket_path());
    match error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
