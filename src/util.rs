use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Roda um comando e devolve a saida padrao. Em caso de falha devolve
/// a mensagem de erro do proprio comando, ou o status de saida.
pub fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if err.is_empty() {
            Err(format!("{program}: {}", out.status))
        } else {
            Err(format!("{program}: {err}"))
        }
    }
}

/// Data e hora local no formato `2026-12-06_03-15-42`.
pub fn timestamp() -> String {
    local_time(c"%Y-%m-%d_%H-%M-%S")
}

/// `dir/Prefixo_<hora>.ext`, ou `..._2.ext`, `..._3.ext` se ja existir (dois
/// saves no mesmo segundo). O arquivo fica criado, vazio, para ninguem pegar o
/// mesmo nome; quem escreve depois o substitui. Nunca devolve um arquivo que
/// ja existia (quem chama pode apaga-lo se der erro).
pub fn unique_path(
    dir: &std::path::Path,
    prefix: &str,
    ext: &str,
) -> Result<std::path::PathBuf, String> {
    let stamp = timestamp();
    for n in 1..=100 {
        let name = if n == 1 {
            format!("{prefix}_{stamp}.{ext}")
        } else {
            format!("{prefix}_{stamp}_{n}.{ext}")
        };
        let path = dir.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Err(format!(
        "{}: too many files with the same name",
        dir.display()
    ))
}

/// Hora local formatada pelo `strftime` (ex. `%H:%M`).
pub fn local_time(fmt: &std::ffi::CStr) -> String {
    // SAFETY: time/localtime_r/strftime recebem ponteiros validos e um buffer
    // com o tamanho informado.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        let mut buf = [0u8; 64];
        let n = libc::strftime(buf.as_mut_ptr().cast(), buf.len(), fmt.as_ptr(), &tm);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

/// Abre um arquivo ou pasta no programa padrao, sem esperar.
pub fn open(path: &Path) {
    let _ = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Troca `~/` pelo caminho da home.
pub fn expand_tilde(s: &str) -> PathBuf {
    if s == "~" {
        home()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(s)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unique_path_never_repeats() {
        let dir = std::env::temp_dir().join(format!("clipr-nome-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = super::unique_path(&dir, "Replay", "mp4").unwrap();
        let b = super::unique_path(&dir, "Replay", "mp4").unwrap();
        assert_ne!(a, b);
        assert!(a.is_file() && b.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
