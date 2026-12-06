//! clipr: replay de jogos estilo ShadowPlay para GNOME.
//!
//! Um programa so: sem argumentos abre a janela; `clipr daemon` e o servico
//! que grava; `save` e `print` sao o que os atalhos chamam; `cut` e o corte
//! do visualizador.

mod config;
mod daemon;
mod feedback;
mod ipc;
mod keys;
mod mixer;
mod monitors;
mod service;
mod ui;
mod util;

use config::{Config, CODECS, QUALITIES};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const HELP: &str = "\
clipr: ShadowPlay-style game clips

  clipr                    opens the overlay (replay, gallery, audio, settings)
  clipr overlay            the same; run again, it closes (use it in a shortcut, Alt+Z)
  clipr save               saves the last seconds (use it in a shortcut)
  clipr print              takes a screenshot of the recorded monitor
  clipr cut FILE START END saves a copy of a clip with only START to END (seconds)
  clipr status             shows whether the replay is running
  clipr install [options]  turns the replay on at login and creates the shortcuts
  clipr uninstall          turns the replay off and removes the shortcuts
  clipr daemon             the replay service (systemd runs this one)

install options (saved in the configuration):
  --seconds N          replay length (default 120)
  --fps N              frames per second (default 60)
  --dir FOLDER         where to save (default ~/Videos/Clipes)
  --monitor NAME       monitor, e.g. HDMI-1, or 'auto' (the largest connected)
  --quality Q          medium, high, very_high or ultra
  --codec C            h264, hevc or av1
  --no-mic             don't record the microphone
  --key KEY            clip shortcut, e.g. '<Alt>F10' (default), or 'none'
  --print-key KEY      screenshot shortcut, e.g. '<Alt>F12' (default), or 'none'
  --overlay-key KEY    overlay shortcut, e.g. '<Alt>z' (default), or 'none'
";

/// `CLIPR_LOG=1`: mostra no terminal os avisos das bibliotecas (egui, eframe).
struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("{} {}: {}", r.level(), r.target(), r.args());
        }
    }
    fn flush(&self) {}
}

fn main() -> ExitCode {
    if std::env::var_os("CLIPR_LOG").is_some() {
        let _ = log::set_logger(&StderrLog);
        log::set_max_level(log::LevelFilter::Warn);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let result = match cmd {
        "" | "ui" | "overlay" => ui::run(),
        "daemon" | "run" => daemon::run(),
        "save" => save(&args[1..]),
        "print" => print(&args[1..]),
        "cut" => ui::cut(&args[1..]),
        "status" => status(),
        "install" => install(&args[1..]),
        "uninstall" => uninstall(),
        "help" | "-h" | "--help" => {
            print!("{HELP}");
            Ok(())
        }
        other => Err(format!("unknown command: {other}\n\n{HELP}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Valor de uma opcao `--nome valor` (as do overlay: `--trim`, `--delay-ms`).
fn opt(args: &[String], name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1).cloned()
}

fn save(args: &[String]) -> Result<(), String> {
    let cfg = Config::load();
    // O overlay pede para cortar o fim: o tempo em que ele ficou aberto.
    let req = match opt(args, "--trim").and_then(|t| t.parse::<f64>().ok()) {
        Some(t) => format!("save {t:.2}"),
        None => "save".to_string(),
    };
    match ipc::request(&req, Duration::from_secs(60)) {
        Ok(path) => {
            println!("{path}");
            if cfg.sound {
                feedback::play_sound();
            }
            if cfg.notify {
                // Fica esperando o clique em "Open" / "Open folder".
                feedback::notify_file("Clip saved", &PathBuf::from(path), "video-x-generic");
            }
            Ok(())
        }
        Err(e) => {
            if cfg.notify {
                feedback::notify("Clip failed", &capitalize(&e), "dialog-error");
            }
            Err(e)
        }
    }
}

fn print(args: &[String]) -> Result<(), String> {
    let cfg = Config::load();
    // Do overlay: espera ele sumir da tela antes de tirar o print.
    if let Some(ms) = opt(args, "--delay-ms").and_then(|t| t.parse::<u64>().ok()) {
        std::thread::sleep(Duration::from_millis(ms.min(5000)));
    }
    match ipc::request("print", Duration::from_secs(20)) {
        Ok(path) => {
            println!("{path}");
            if cfg.sound {
                feedback::play_sound();
            }
            if cfg.notify {
                feedback::notify_file("Screenshot saved", &PathBuf::from(path), "image-x-generic");
            }
            Ok(())
        }
        Err(e) => {
            if cfg.notify {
                feedback::notify("Screenshot failed", &capitalize(&e), "dialog-error");
            }
            Err(e)
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn status() -> Result<(), String> {
    let cfg = Config::load();
    match ipc::request("status", Duration::from_secs(3)) {
        Ok(s) => {
            let f: std::collections::HashMap<_, _> = ipc::parse_fields(&s).into_iter().collect();
            let get = |k: &str| f.get(k).cloned().unwrap_or_default();
            let mb = get("bytes").parse::<u64>().unwrap_or(0) / (1024 * 1024);
            println!(
                "replay on: {} {}x{} {} fps, {}s of {}s stored ({mb} MB)",
                get("monitor"),
                get("width"),
                get("height"),
                get("fps"),
                get("buffered").split('.').next().unwrap_or("0"),
                get("seconds"),
            );
            println!(
                "encoder:   {} (capture via {})",
                get("encoder"),
                get("capture")
            );
        }
        Err(_) => match service::state().as_str() {
            "failed" => println!(
                "the replay stopped: {}",
                service::last_error()
                    .unwrap_or_else(|| "see journalctl --user -u clipr-replay".into())
            ),
            "activating" | "active" => println!("the replay is starting..."),
            s => println!("replay off ({s})"),
        },
    }
    println!(
        "config:    {}s, {} fps, quality {}, {}",
        cfg.seconds,
        cfg.fps,
        cfg.quality_label(),
        cfg.codec
    );
    println!("folder:    {}", cfg.dir.display());
    println!(
        "shortcuts: clip {}, screenshot {}, overlay {}",
        keys::pretty(&cfg.key),
        keys::pretty(&cfg.print_key),
        keys::pretty(&cfg.overlay_key)
    );
    Ok(())
}

fn install(opts: &[String]) -> Result<(), String> {
    let mut cfg = Config::load();
    let mut it = opts.iter();
    while let Some(o) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match o.as_str() {
            "--seconds" => cfg.seconds = val(o)?.parse().map_err(|_| "invalid --seconds")?,
            "--fps" => cfg.fps = val(o)?.parse().map_err(|_| "invalid --fps")?,
            "--dir" => cfg.dir = util::expand_tilde(&val(o)?),
            "--monitor" => {
                let m = val(o)?;
                cfg.monitor = if m == "auto" { String::new() } else { m };
            }
            "--quality" => {
                let q = val(o)?;
                if !QUALITIES.iter().any(|x| x.0 == q) {
                    return Err(format!("invalid --quality: {q}"));
                }
                cfg.quality = q;
            }
            "--codec" => {
                let c = val(o)?;
                if !CODECS.iter().any(|x| x.0 == c) {
                    return Err(format!("invalid --codec: {c}"));
                }
                cfg.codec = c;
            }
            "--no-mic" => cfg.mic = false,
            "--key" => cfg.key = none_to_empty(val(o)?),
            "--print-key" => cfg.print_key = none_to_empty(val(o)?),
            "--overlay-key" => cfg.overlay_key = none_to_empty(val(o)?),
            other => return Err(format!("unknown option: {other}")),
        }
    }
    service::install(&cfg)?;
    println!("Replay on: {}s, {} fps.", cfg.seconds, cfg.fps);
    match keys::apply(&cfg, &service::clipr_exe()) {
        Ok(()) => println!(
            "Shortcuts: clip {}, screenshot {}, overlay {}.",
            keys::pretty(&cfg.key),
            keys::pretty(&cfg.print_key),
            keys::pretty(&cfg.overlay_key)
        ),
        Err(e) => println!(
            "Couldn't create the shortcuts ({e}); add `{} save` to the system shortcuts.",
            service::clipr_exe().display()
        ),
    }
    Ok(())
}

fn none_to_empty(s: String) -> String {
    if s.eq_ignore_ascii_case("none") {
        String::new()
    } else {
        s
    }
}

fn uninstall() -> Result<(), String> {
    service::uninstall()?;
    println!("Replay off and shortcuts removed.");
    Ok(())
}
