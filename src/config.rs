//! Configuracao em `~/.config/clipr/config`, um `chave=valor` por linha.

use crate::util::{expand_tilde, home};
use std::path::PathBuf;

/// Sobe quando muda algo que exige reaplicar o servico.
pub const VERSION: u32 = 4;

pub const QUALITIES: [(&str, &str); 4] = [
    ("medium", "Medium"),
    ("high", "High"),
    ("very_high", "Very high"),
    ("ultra", "Ultra"),
];

/// (valor, nome, explicacao curta)
pub const CODECS: [(&str, &str); 3] = [("h264", "H.264"), ("hevc", "HEVC"), ("av1", "AV1")];

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub version: u32,
    /// Duracao do replay em segundos.
    pub seconds: u32,
    pub fps: u32,
    pub dir: PathBuf,
    /// Nome do monitor no GNOME (ex. `HDMI-1`). Vazio = o maior conectado.
    pub monitor: String,
    pub quality: String,
    pub system_audio: bool,
    pub mic: bool,
    /// Grava computador e microfone em faixas de audio separadas.
    pub separate_tracks: bool,
    /// Atalho do clipe no formato do GNOME (`<Alt>F10`), ou vazio.
    pub key: String,
    /// Atalho do print, ou vazio.
    pub print_key: String,
    /// Atalho que abre e fecha o overlay, ou vazio.
    pub overlay_key: String,
    pub notify: bool,
    pub sound: bool,
    pub system_volume: u32,
    pub mic_volume: u32,
    pub codec: String,
    pub cursor: bool,
    /// Liga o replay sozinho quando a sessao do GNOME abre.
    pub autostart: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: VERSION,
            seconds: 120,
            fps: 60,
            dir: home().join("Videos/Clipes"),
            monitor: String::new(),
            quality: "very_high".into(),
            system_audio: true,
            mic: true,
            separate_tracks: false,
            key: "<Alt>F10".into(),
            print_key: "<Alt>F12".into(),
            overlay_key: "<Alt>z".into(),
            notify: true,
            sound: true,
            system_volume: 100,
            mic_volume: 100,
            codec: "h264".into(),
            cursor: false,
            autostart: true,
        }
    }
}

pub fn path() -> PathBuf {
    home().join(".config/clipr/config")
}

fn parse_bool(v: &str) -> Option<bool> {
    match v {
        "true" | "yes" | "1" => Some(true),
        "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// Atalho salvo: `none` e vazio querem dizer "sem atalho".
fn parse_key(v: &str) -> String {
    if v.eq_ignore_ascii_case("none") {
        String::new()
    } else {
        v.to_string()
    }
}

impl Config {
    /// Le a configuracao. Sem arquivo, ou com linhas invalidas, usa o padrao.
    pub fn load() -> Self {
        match std::fs::read_to_string(path()) {
            Ok(text) => Self::parse(&text),
            // Sem arquivo ainda: nada foi aplicado.
            Err(_) => Self {
                version: 0,
                ..Self::default()
            },
        }
    }

    pub fn parse(text: &str) -> Self {
        let mut c = Self {
            version: 0,
            ..Self::default()
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "version" => c.version = v.parse().unwrap_or(0),
                "seconds" => c.seconds = v.parse().unwrap_or(c.seconds),
                "fps" => c.fps = v.parse().unwrap_or(c.fps),
                "dir" if !v.is_empty() => c.dir = expand_tilde(v),
                // Nomes antigos do DRM (HDMI-A-1) viram os do GNOME (HDMI-1).
                "monitor" => {
                    c.monitor = if v == "auto" {
                        String::new()
                    } else {
                        crate::monitors::gnome_name(v)
                    }
                }
                "quality" if QUALITIES.iter().any(|q| q.0 == v) => c.quality = v.into(),
                "codec" if CODECS.iter().any(|q| q.0 == v) => c.codec = v.into(),
                "system_audio" => c.system_audio = parse_bool(v).unwrap_or(c.system_audio),
                "mic" => c.mic = parse_bool(v).unwrap_or(c.mic),
                "separate_tracks" => c.separate_tracks = parse_bool(v).unwrap_or(c.separate_tracks),
                "key" => c.key = parse_key(v),
                "print_key" => c.print_key = parse_key(v),
                "overlay_key" => c.overlay_key = parse_key(v),
                "notify" => c.notify = parse_bool(v).unwrap_or(c.notify),
                "sound" => c.sound = parse_bool(v).unwrap_or(c.sound),
                "system_volume" => c.system_volume = v.parse().unwrap_or(c.system_volume),
                "mic_volume" => c.mic_volume = v.parse().unwrap_or(c.mic_volume),
                "cursor" => c.cursor = parse_bool(v).unwrap_or(c.cursor),
                "autostart" => c.autostart = parse_bool(v).unwrap_or(c.autostart),
                _ => {}
            }
        }
        c.system_volume = c.system_volume.min(200);
        c.mic_volume = c.mic_volume.min(200);
        c
    }

    pub fn to_text(&self) -> String {
        let key = |k: &str| {
            if k.is_empty() {
                "none".to_string()
            } else {
                k.to_string()
            }
        };
        format!(
            "version={}\nseconds={}\nfps={}\ndir={}\nmonitor={}\nquality={}\n\
             system_audio={}\nmic={}\nseparate_tracks={}\nkey={}\nprint_key={}\noverlay_key={}\n\
             notify={}\nsound={}\nsystem_volume={}\nmic_volume={}\ncodec={}\n\
             cursor={}\nautostart={}\n",
            VERSION,
            self.seconds,
            self.fps,
            self.dir.display(),
            self.monitor,
            self.quality,
            self.system_audio,
            self.mic,
            self.separate_tracks,
            key(&self.key),
            key(&self.print_key),
            key(&self.overlay_key),
            self.notify,
            self.sound,
            self.system_volume,
            self.mic_volume,
            self.codec,
            self.cursor,
            self.autostart,
        )
    }

    pub fn save(&self) -> Result<(), String> {
        let p = path();
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&p, self.to_text()).map_err(|e| format!("{}: {e}", p.display()))
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.seconds == 0 || self.fps == 0 {
            return Err("length and FPS must be greater than zero".into());
        }
        Ok(())
    }

    /// O gravador precisa reiniciar para pegar a diferenca entre `self` e `other`?
    /// Avisos, volumes e atalhos mudam sem reiniciar.
    pub fn needs_restart(&self, other: &Config) -> bool {
        let strip = |c: &Config| Config {
            version: 0,
            key: String::new(),
            print_key: String::new(),
            overlay_key: String::new(),
            notify: false,
            sound: false,
            system_volume: 0,
            mic_volume: 0,
            autostart: false,
            ..c.clone()
        };
        strip(self) != strip(other)
    }

    pub fn quality_label(&self) -> &'static str {
        QUALITIES
            .iter()
            .find(|q| q.0 == self.quality)
            .map(|q| q.1)
            .unwrap_or("?")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let c = Config {
            monitor: "HDMI-1".into(),
            print_key: String::new(),
            codec: "av1".into(),
            ..Config::default()
        };
        let back = Config::parse(&c.to_text());
        assert_eq!(back, c);
        assert!(c.to_text().contains("print_key=none\n"));
    }

    #[test]
    fn reads_old_file() {
        let text = "version=2\nseconds=120\nfps=60\ndir=/home/x/Videos/Clipes\n\
                    monitor=HDMI-A-1\nquality=very_high\nsystem_audio=true\nmic=true\n\
                    separate_tracks=true\nkey=<Alt>F10\nprint_key=<Alt>F1\nnotify=true\n\
                    sound=true\nsystem_volume=100\nmic_volume=100\ncodec=h264\n\
                    disk_buffer=false\ncursor=false\n";
        let c = Config::parse(text);
        assert_eq!(c.version, 2);
        assert_eq!(c.monitor, "HDMI-1");
        assert_eq!(c.print_key, "<Alt>F1");
        assert!(c.separate_tracks);
        assert_eq!(c.dir, PathBuf::from("/home/x/Videos/Clipes"));
    }

    #[test]
    fn bad_values_keep_defaults() {
        let c = Config::parse("quality=insane\nfps=abc\ncodec=mpeg2\n");
        assert_eq!(c.quality, "very_high");
        assert_eq!(c.fps, 60);
        assert_eq!(c.codec, "h264");
    }

    #[test]
    fn restart_only_for_recorder_changes() {
        let a = Config::default();
        let mut b = a.clone();
        b.notify = false;
        b.mic_volume = 40;
        b.key = "<Control>F9".into();
        b.overlay_key = String::new();
        assert!(!a.needs_restart(&b));
        b.fps = 30;
        assert!(a.needs_restart(&b));
    }
}
