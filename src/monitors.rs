//! Monitores conectados, perguntados ao GNOME (org.gnome.Mutter.DisplayConfig),
//! com os mesmos nomes que a gravacao de tela usa (`HDMI-1`, `DP-2`...).
//! Sem o GNOME, le `/sys/class/drm` e converte os nomes.

use crate::config::Config;
use std::collections::HashMap;
use zbus::zvariant::OwnedValue;

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// Nome do conector no GNOME, ex. `HDMI-1`.
    pub name: String,
    /// Nome do aparelho, ex. `LG ULTRAWIDE`.
    pub label: String,
    pub width: u32,
    pub height: u32,
}

impl Monitor {
    pub fn area(&self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

type Mode = (
    String,
    i32,
    i32,
    f64,
    f64,
    Vec<f64>,
    HashMap<String, OwnedValue>,
);
type MonitorInfo = (
    (String, String, String, String),
    Vec<Mode>,
    HashMap<String, OwnedValue>,
);
type Logical = (
    i32,
    i32,
    f64,
    u32,
    bool,
    Vec<(String, String, String, String)>,
    HashMap<String, OwnedValue>,
);
type State = (
    u32,
    Vec<MonitorInfo>,
    Vec<Logical>,
    HashMap<String, OwnedValue>,
);

fn flag(props: &HashMap<String, OwnedValue>, key: &str) -> bool {
    props
        .get(key)
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(false)
}

fn from_gnome() -> Option<Vec<Monitor>> {
    let conn = zbus::blocking::Connection::session().ok()?;
    let proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.gnome.Mutter.DisplayConfig",
        "/org/gnome/Mutter/DisplayConfig",
        "org.gnome.Mutter.DisplayConfig",
    )
    .ok()?;
    let (_, monitors, _, _): State = proxy.call("GetCurrentState", &()).ok()?;
    let list = monitors
        .into_iter()
        .filter_map(|((connector, vendor, product, _), modes, props)| {
            // So os ligados (com modo atual).
            let current = modes.iter().find(|m| flag(&m.6, "is-current"))?;
            let label = props
                .get("display-name")
                .and_then(|v| String::try_from(v.clone()).ok())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("{vendor} {product}").trim().to_string());
            Some(Monitor {
                name: connector,
                label,
                width: current.1.max(0) as u32,
                height: current.2.max(0) as u32,
            })
        })
        .collect();
    Some(list)
}

/// Nome do DRM (`HDMI-A-1`) para o nome do GNOME (`HDMI-1`).
pub fn gnome_name(drm: &str) -> String {
    drm.replacen("HDMI-A-", "HDMI-", 1)
        .replacen("HDMI-B-", "HDMI-", 1)
}

fn from_sysfs() -> Vec<Monitor> {
    let mut list = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return list;
    };
    for e in entries.flatten() {
        let file_name = e.file_name();
        let file_name = file_name.to_string_lossy();
        let Some((card, name)) = file_name.split_once('-') else {
            continue;
        };
        if !card.starts_with("card") {
            continue;
        }
        let dir = e.path();
        let status = std::fs::read_to_string(dir.join("status")).unwrap_or_default();
        if status.trim() != "connected" {
            continue;
        }
        let modes = std::fs::read_to_string(dir.join("modes")).unwrap_or_default();
        let (width, height) = modes
            .lines()
            .filter_map(parse_mode)
            .max_by_key(|(w, h)| *w as u64 * *h as u64)
            .unwrap_or((0, 0));
        list.push(Monitor {
            name: gnome_name(name),
            label: String::new(),
            width,
            height,
        });
    }
    list
}

/// Monitores conectados, o maior primeiro.
pub fn monitors() -> Vec<Monitor> {
    let mut list = from_gnome()
        .filter(|l| !l.is_empty())
        .unwrap_or_else(from_sysfs);
    list.sort_by(|a, b| b.area().cmp(&a.area()).then(a.name.cmp(&b.name)));
    list
}

fn parse_mode(line: &str) -> Option<(u32, u32)> {
    let (w, h) = line.trim().split_once('x')?;
    let h: String = h.chars().take_while(|c| c.is_ascii_digit()).collect();
    Some((w.parse().ok()?, h.parse().ok()?))
}

/// O monitor da configuracao, se estiver conectado; senao o maior conectado.
/// Aceita tambem o nome antigo do DRM (`HDMI-A-1`).
pub fn pick(cfg: &Config) -> Option<Monitor> {
    let list = monitors();
    let wanted = gnome_name(&cfg.monitor);
    if let Some(m) = list
        .iter()
        .find(|m| m.name == cfg.monitor || m.name == wanted)
    {
        return Some(m.clone());
    }
    list.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(parse_mode("2560x1440"), Some((2560, 1440)));
        assert_eq!(parse_mode("1920x1080i"), Some((1920, 1080)));
        assert_eq!(parse_mode("lixo"), None);
    }

    #[test]
    fn names() {
        assert_eq!(gnome_name("HDMI-A-1"), "HDMI-1");
        assert_eq!(gnome_name("DP-2"), "DP-2");
        assert_eq!(gnome_name("eDP-1"), "eDP-1");
    }
}
