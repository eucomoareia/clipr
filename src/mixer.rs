//! Mixer de audio do sistema, como o do Win+G: volume e mudo da saida, do
//! microfone e de cada app tocando som. Fala com o PipeWire pelo `pactl`
//! (o servidor PulseAudio do PipeWire), que devolve JSON.

use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Command;

/// Uma saida (caixa, fone, HDMI) ou entrada (microfone).
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub name: String,
    pub label: String,
    pub volume: u32,
    pub mute: bool,
}

/// Um app tocando som. Um app pode ter varios streams (abas do navegador,
/// chamadas): mexer no volume muda todos juntos.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    /// Chave estavel do app (o nome), para lembrar o valor arrastado.
    pub key: String,
    pub name: String,
    /// Nome do icone no tema (`google-chrome`) ou do executavel.
    pub icon: String,
    pub ids: Vec<u32>,
    pub volume: u32,
    pub mute: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub sinks: Vec<Device>,
    pub default_sink: String,
    pub sources: Vec<Device>,
    pub default_source: String,
    pub apps: Vec<App>,
}

impl Snapshot {
    pub fn sink(&self) -> Option<&Device> {
        self.sinks.iter().find(|d| d.name == self.default_sink)
    }
    pub fn source(&self) -> Option<&Device> {
        self.sources.iter().find(|d| d.name == self.default_source)
    }
}

/// O que mudar. Volume em % (0 a 150).
#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    SinkVolume(String, u32),
    SinkMute(String, bool),
    SourceVolume(String, u32),
    SourceMute(String, bool),
    DefaultSink(String),
    DefaultSource(String),
    AppVolume(Vec<u32>, u32),
    AppMute(Vec<u32>, bool),
}

impl Cmd {
    /// Dois comandos com a mesma chave: so o mais novo importa (arrastar um
    /// slider manda dezenas de volumes; so o ultimo precisa ser aplicado).
    pub fn key(&self) -> String {
        match self {
            Cmd::SinkVolume(n, _) => format!("sv {n}"),
            Cmd::SinkMute(n, _) => format!("sm {n}"),
            Cmd::SourceVolume(n, _) => format!("ov {n}"),
            Cmd::SourceMute(n, _) => format!("om {n}"),
            Cmd::DefaultSink(_) => "ds".into(),
            Cmd::DefaultSource(_) => "do".into(),
            Cmd::AppVolume(ids, _) => format!("av {ids:?}"),
            Cmd::AppMute(ids, _) => format!("am {ids:?}"),
        }
    }

    pub fn run(&self) -> Result<(), String> {
        let pct = |v: &u32| format!("{}%", (*v).min(150));
        let flag = |m: &bool| if *m { "1" } else { "0" }.to_string();
        let calls: Vec<Vec<String>> = match self {
            Cmd::SinkVolume(n, v) => vec![vec!["set-sink-volume".into(), n.clone(), pct(v)]],
            Cmd::SinkMute(n, m) => vec![vec!["set-sink-mute".into(), n.clone(), flag(m)]],
            Cmd::SourceVolume(n, v) => {
                vec![vec!["set-source-volume".into(), n.clone(), pct(v)]]
            }
            Cmd::SourceMute(n, m) => vec![vec!["set-source-mute".into(), n.clone(), flag(m)]],
            Cmd::DefaultSink(n) => vec![vec!["set-default-sink".into(), n.clone()]],
            Cmd::DefaultSource(n) => vec![vec!["set-default-source".into(), n.clone()]],
            Cmd::AppVolume(ids, v) => ids
                .iter()
                .map(|id| vec!["set-sink-input-volume".into(), id.to_string(), pct(v)])
                .collect(),
            Cmd::AppMute(ids, m) => ids
                .iter()
                .map(|id| vec!["set-sink-input-mute".into(), id.to_string(), flag(m)])
                .collect(),
        };
        for args in calls {
            pactl(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
        }
        Ok(())
    }
}

fn pactl(args: &[&str]) -> Result<String, String> {
    let out = Command::new("pactl")
        .args(args)
        .output()
        .map_err(|e| format!("pactl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("pactl {}: {err}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn list(kind: &str) -> Result<Vec<Value>, String> {
    let text = pactl(&["-f", "json", "list", kind])?;
    match serde_json::from_str(&text) {
        Ok(Value::Array(a)) => Ok(a),
        Ok(_) => Ok(Vec::new()),
        Err(e) => Err(format!("pactl list {kind}: {e}")),
    }
}

/// Le tudo de uma vez.
pub fn snapshot() -> Result<Snapshot, String> {
    Ok(Snapshot {
        sinks: list("sinks")?.iter().filter_map(device).collect(),
        default_sink: pactl(&["get-default-sink"])?.trim().to_string(),
        sources: list("sources")?.iter().filter_map(device).collect(),
        default_source: pactl(&["get-default-source"])?.trim().to_string(),
        apps: apps(&list("sink-inputs")?),
    })
}

fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get("properties")?.get(key)?.as_str()
}

/// Maior volume entre os canais, em %.
fn volume(v: &Value) -> u32 {
    v.get("volume")
        .and_then(Value::as_object)
        .map(|chans| {
            chans
                .values()
                .filter_map(|c| c.get("value_percent")?.as_str())
                .filter_map(|p| p.trim().trim_end_matches('%').parse::<u32>().ok())
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

fn mute(v: &Value) -> bool {
    v.get("mute").and_then(Value::as_bool).unwrap_or(false)
}

/// So aparelhos de verdade: ficam de fora os "Monitor of ..." e as saidas
/// virtuais (sem `device.class = sound`).
fn device(v: &Value) -> Option<Device> {
    if prop(v, "device.class") != Some("sound") {
        return None;
    }
    let name = v.get("name")?.as_str()?.to_string();
    let label = v
        .get("description")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&name)
        .to_string();
    Some(Device {
        name,
        label,
        volume: volume(v),
        mute: mute(v),
    })
}

/// Agrupa os streams por app; o app fica mudo se todos estao mudos e o
/// volume e o maior deles.
fn apps(inputs: &[Value]) -> Vec<App> {
    let mut by_app: BTreeMap<String, App> = BTreeMap::new();
    for v in inputs {
        let Some(id) = v.get("index").and_then(Value::as_u64) else {
            continue;
        };
        let binary = prop(v, "application.process.binary").unwrap_or("");
        let name = prop(v, "application.name")
            .or_else(|| prop(v, "media.name"))
            .filter(|s| !s.is_empty())
            .unwrap_or(binary);
        if name.is_empty() || is_ours(v) {
            continue;
        }
        let icon = prop(v, "application.icon_name")
            .filter(|s| !s.is_empty())
            .unwrap_or(binary)
            .to_string();
        let key = name.to_lowercase();
        let entry = by_app.entry(key.clone()).or_insert_with(|| App {
            key,
            name: name.to_string(),
            icon,
            ids: Vec::new(),
            volume: 0,
            mute: true,
        });
        entry.ids.push(id as u32);
        entry.volume = entry.volume.max(volume(v));
        entry.mute &= mute(v);
    }
    by_app.into_values().collect()
}

/// O som de confirmacao do proprio clipr (paplay) nao entra no mixer.
fn is_ours(v: &Value) -> bool {
    prop(v, "application.process.binary") == Some("paplay")
        && prop(v, "media.name").is_some_and(|m| m.contains("confirm"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_streams_by_app() {
        let json = r#"[
          {"index":114,"mute":false,"volume":{"front-left":{"value_percent":"100%"},"front-right":{"value_percent":"80%"}},
           "properties":{"application.name":"Google Chrome","application.icon_name":"google-chrome","application.process.binary":"chrome"}},
          {"index":115,"mute":true,"volume":{"mono":{"value_percent":"40%"}},
           "properties":{"application.name":"Google Chrome","application.process.binary":"chrome"}},
          {"index":159,"mute":false,"volume":{"front-left":{"value_percent":"55%"}},
           "properties":{"application.name":"Godot Engine Editor","application.process.binary":"godot"}},
          {"index":160,"mute":false,"volume":{},"properties":{}}
        ]"#;
        let v: Vec<Value> = serde_json::from_str(json).unwrap();
        let a = apps(&v);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].name, "Godot Engine Editor");
        assert_eq!(a[0].icon, "godot");
        assert_eq!(a[1].ids, vec![114, 115]);
        assert_eq!(a[1].volume, 100);
        assert!(!a[1].mute);
        assert_eq!(a[1].icon, "google-chrome");
    }

    #[test]
    fn only_real_devices() {
        let json = r#"[
          {"name":"alsa_output.x","description":"Caixa","mute":false,
           "volume":{"front-left":{"value_percent":"33%"}},"properties":{"device.class":"sound"}},
          {"name":"alsa_output.x.monitor","description":"Monitor of Caixa","mute":false,
           "volume":{},"properties":{"device.class":"monitor"}},
          {"name":"clipr_game","description":"clipr_gravacao","mute":false,"volume":{},"properties":{}}
        ]"#;
        let v: Vec<Value> = serde_json::from_str(json).unwrap();
        let d: Vec<Device> = v.iter().filter_map(device).collect();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].label, "Caixa");
        assert_eq!(d[0].volume, 33);
    }

    #[test]
    fn same_target_same_key() {
        assert_eq!(
            Cmd::AppVolume(vec![1, 2], 10).key(),
            Cmd::AppVolume(vec![1, 2], 90).key()
        );
        assert_ne!(
            Cmd::SinkVolume("a".into(), 1).key(),
            Cmd::SinkMute("a".into(), true).key()
        );
    }
}
