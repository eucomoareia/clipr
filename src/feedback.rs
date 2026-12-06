//! Som e notificacao ao salvar.

use crate::util::{self, home};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn sound_path() -> PathBuf {
    home().join(".local/share/clipr/confirm.mp3")
}

/// Toca o som de confirmacao sem esperar.
pub fn play_sound() {
    let _ = Command::new("paplay")
        .arg(sound_path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Notificacao simples, sem botoes.
pub fn notify(title: &str, body: &str, icon: &str) {
    let _ = Command::new("notify-send")
        .args(["-a", "clipr", "-i", icon, title, body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Notificacao com os botoes "Open" e "Open folder". Fica esperando o
/// clique (ou a notificacao fechar), entao chame numa thread ou no fim do
/// processo.
pub fn notify_file(title: &str, file: &Path, icon: &str) {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let out = Command::new("notify-send")
        .args([
            "-a",
            "clipr",
            "-i",
            icon,
            "-A",
            "open=Open",
            "-A",
            "folder=Open folder",
            title,
            &name,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(out) = out else { return };
    match String::from_utf8_lossy(&out.stdout).trim() {
        "open" => util::open(file),
        "folder" => {
            if let Some(dir) = file.parent() {
                util::open(dir);
            }
        }
        _ => {}
    }
}
