//! Servico do systemd (`clipr-replay.service`) que deixa o replay ligado.

use crate::config::Config;
use crate::keys;
use crate::util::{home, run};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const UNIT: &str = "clipr-replay.service";

pub fn unit_path() -> PathBuf {
    home().join(".config/systemd/user").join(UNIT)
}

/// Caminho deste executavel.
pub fn clipr_exe() -> PathBuf {
    std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .unwrap_or_else(|_| home().join(".local/bin/clipr"))
}

pub fn unit_text(exe: &std::path::Path) -> String {
    format!(
        "[Unit]\n\
         Description=clipr: replay de jogos\n\
         After=graphical-session.target pipewire.service\n\
         PartOf=graphical-session.target\n\
         StartLimitIntervalSec=120\n\
         StartLimitBurst=5\n\
         \n\
         [Service]\n\
         ExecStart=\"{}\" daemon\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=graphical-session.target\n",
        exe.display()
    )
}

/// O arquivo do servico e o que esta versao escreveria?
pub fn unit_up_to_date() -> bool {
    std::fs::read_to_string(unit_path())
        .map(|t| t == unit_text(&clipr_exe()))
        .unwrap_or(false)
}

fn systemctl(args: &[&str]) -> Result<String, String> {
    let mut all = vec!["--user"];
    all.extend_from_slice(args);
    run("systemctl", &all)
}

/// `active`, `inactive`, `failed`, `activating`...
pub fn state() -> String {
    // is-active sai com erro quando nao esta ativo, mas imprime o estado.
    let out = std::process::Command::new("systemctl")
        .args(["--user", "is-active", UNIT])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        Err(_) => "unknown".into(),
    }
}

/// Ultima linha de erro do servico no journal.
pub fn last_error() -> Option<String> {
    let log = run(
        "journalctl",
        &["--user", "-u", UNIT, "-n", "40", "-o", "cat", "--no-pager"],
    )
    .ok()?;
    let lines: Vec<&str> = log
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .iter()
        .rev()
        .find(|l| l.starts_with("error:") || l.starts_with("erro:"))
        .or_else(|| lines.last())
        .map(|l| {
            // Sem o prefixo do log e com maiuscula, para mostrar no overlay.
            let l = l
                .trim_start_matches("error:")
                .trim_start_matches("erro:")
                .trim();
            let mut c = l.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        })
}

/// Grava a configuracao, (re)escreve o servico, liga no login e reinicia o
/// replay. Devolve erro se o replay nao ficar de pe.
pub fn install(cfg: &Config) -> Result<(), String> {
    cfg.validate()?;
    cfg.save()?;
    let unit = unit_path();
    if let Some(dir) = unit.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&unit, unit_text(&clipr_exe()))
        .map_err(|e| format!("{}: {e}", unit.display()))?;
    systemctl(&["daemon-reload"])?;
    let _ = systemctl(&["reset-failed", UNIT]);
    set_autostart(cfg.autostart)?;
    systemctl(&["restart", UNIT])?;

    // Espera o replay responder com imagem, ou cair.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(300));
        if let Ok(st) = crate::ipc::request("status", Duration::from_secs(2)) {
            let ok = crate::ipc::parse_fields(&st)
                .iter()
                .any(|(k, v)| k == "width" && v != "0");
            if ok {
                return Ok(());
            }
        }
        if matches!(state().as_str(), "failed" | "inactive") {
            break;
        }
    }
    match state().as_str() {
        "active" => Err("the replay started, but no screen image has arrived yet".into()),
        other => Err(last_error().unwrap_or_else(|| format!("the replay is {other}"))),
    }
}

/// Liga ou nao o replay sozinho quando a sessao do GNOME abre (ao ligar o
/// PC e entrar). `reenable` tambem troca o alvo antigo (`default.target`,
/// que subia antes do GNOME e falhava) pelo `graphical-session.target`.
pub fn set_autostart(on: bool) -> Result<(), String> {
    let cmd = if on { "reenable" } else { "disable" };
    systemctl(&[cmd, UNIT]).map(|_| ())
}

/// So para o replay agora; se estiver para ligar sozinho, volta no proximo
/// login. Configuracao e atalhos ficam.
pub fn stop() -> Result<(), String> {
    systemctl(&["stop", UNIT]).map(|_| ())
}

/// Desliga o replay, tira do login e remove os atalhos.
pub fn uninstall() -> Result<(), String> {
    let _ = systemctl(&["disable", "--now", UNIT]);
    let unit = unit_path();
    if unit.exists() {
        std::fs::remove_file(&unit).map_err(|e| format!("{}: {e}", unit.display()))?;
    }
    let _ = systemctl(&["daemon-reload"]);
    let _ = systemctl(&["reset-failed", UNIT]);
    keys::remove()
}
