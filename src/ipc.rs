//! Conversa com o servico por um socket Unix: uma linha de pedido, uma linha
//! de resposta (`ok ...` ou `erro ...`).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

pub fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        // SAFETY: getuid nao falha.
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/clipr-{}", unsafe { libc::getuid() })));
    dir.join("clipr.sock")
}

/// Manda `cmd` e devolve o que veio depois de `ok `.
pub fn request(cmd: &str, timeout: Duration) -> Result<String, String> {
    let mut s =
        UnixStream::connect(socket_path()).map_err(|_| "the replay isn't running".to_string())?;
    s.set_read_timeout(Some(timeout)).ok();
    s.set_write_timeout(Some(Duration::from_secs(2))).ok();
    writeln!(s, "{cmd}").map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s)
        .read_line(&mut line)
        .map_err(|e| format!("no answer from the replay: {e}"))?;
    let line = line.trim_end();
    if let Some(rest) = line.strip_prefix("ok") {
        Ok(rest.trim_start().to_string())
    } else if let Some(rest) = line.strip_prefix("erro") {
        Err(rest.trim_start().to_string())
    } else {
        Err(format!("unexpected answer from the replay: {line}"))
    }
}

/// `chave=valor;chave=valor` -> pares.
pub fn parse_fields(s: &str) -> Vec<(String, String)> {
    s.split(';')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn fields() {
        let f = super::parse_fields("fps=60;monitor=HDMI-A-1;x");
        assert_eq!(f.len(), 2);
        assert_eq!(f[1], ("monitor".into(), "HDMI-A-1".into()));
    }
}
