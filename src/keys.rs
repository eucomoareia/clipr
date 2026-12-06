//! Atalhos de teclado do GNOME (Configuracoes > Teclado > Atalhos personalizados).

use crate::config::Config;
use crate::util::run;
use std::path::Path;

const SCHEMA: &str = "org.gnome.settings-daemon.plugins.media-keys";
const ITEM_SCHEMA: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
const BASE: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings";

fn item_path(id: &str) -> String {
    format!("{BASE}/{id}/")
}

/// Le a lista `['/a/', '/b/']` (ou `@as []`) do gsettings.
pub fn parse_list(s: &str) -> Vec<String> {
    let s = s.trim().trim_start_matches("@as").trim();
    let s = s.trim_start_matches('[').trim_end_matches(']');
    s.split(',')
        .map(|x| x.trim().trim_matches('\'').trim_matches('"').to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

pub fn format_list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|i| format!("'{i}'")).collect();
    format!("[{}]", inner.join(", "))
}

fn get_list() -> Result<Vec<String>, String> {
    run("gsettings", &["get", SCHEMA, "custom-keybindings"]).map(|s| parse_list(&s))
}

fn set_list(items: &[String]) -> Result<(), String> {
    run(
        "gsettings",
        &["set", SCHEMA, "custom-keybindings", &format_list(items)],
    )
    .map(|_| ())
}

fn set_item(id: &str, name: &str, command: &str, binding: &str) -> Result<(), String> {
    let schema = format!("{ITEM_SCHEMA}:{}", item_path(id));
    run("gsettings", &["set", &schema, "name", name])?;
    run("gsettings", &["set", &schema, "command", command])?;
    run("gsettings", &["set", &schema, "binding", binding])?;
    Ok(())
}

fn reset_item(id: &str) {
    let schema = format!("{ITEM_SCHEMA}:{}", item_path(id));
    for k in ["name", "command", "binding"] {
        let _ = run("gsettings", &["reset", &schema, k]);
    }
}

/// Caminho entre aspas simples se precisar: o GNOME separa o comando do
/// atalho como um shell (um espaco no caminho quebraria o atalho).
fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-+:@%".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Cria ou atualiza os atalhos do clipe e do print. Atalho vazio remove.
pub fn apply(cfg: &Config, clipr: &Path) -> Result<(), String> {
    let exe = shell_quote(&clipr.display().to_string());
    let wanted = [
        ("clipr", "clipr", format!("{exe} save"), &cfg.key),
        (
            "clipr-print",
            "clipr print",
            format!("{exe} print"),
            &cfg.print_key,
        ),
        (
            "clipr-overlay",
            "clipr overlay",
            format!("{exe} overlay"),
            &cfg.overlay_key,
        ),
    ];
    let mut list = get_list()?;
    for (id, name, command, binding) in &wanted {
        let path = item_path(id);
        if binding.is_empty() {
            list.retain(|p| *p != path);
            reset_item(id);
        } else {
            set_item(id, name, command, binding)?;
            if !list.contains(&path) {
                list.push(path);
            }
        }
    }
    set_list(&list)
}

/// Remove os atalhos do clipr.
pub fn remove() -> Result<(), String> {
    let mut list = get_list()?;
    for id in ["clipr", "clipr-print", "clipr-overlay"] {
        let path = item_path(id);
        list.retain(|p| *p != path);
        reset_item(id);
    }
    set_list(&list)
}

/// `<Control><Alt>F10` -> `Ctrl+Alt+F10`.
pub fn pretty(accel: &str) -> String {
    if accel.is_empty() {
        return "None".into();
    }
    let mut out = Vec::new();
    let mut rest = accel;
    while let Some(r) = rest.strip_prefix('<') {
        let Some((m, after)) = r.split_once('>') else {
            break;
        };
        out.push(match m.to_ascii_lowercase().as_str() {
            "control" | "ctrl" | "primary" => "Ctrl".to_string(),
            "alt" | "mod1" => "Alt".to_string(),
            "shift" => "Shift".to_string(),
            "super" | "mod4" => "Super".to_string(),
            other => other.to_string(),
        });
        rest = after;
    }
    let key = match rest {
        "Page_Up" => "PageUp".to_string(),
        "Page_Down" => "PageDown".to_string(),
        "BackSpace" => "Backspace".to_string(),
        "Return" => "Enter".to_string(),
        "space" => "Space".to_string(),
        k if k.chars().count() == 1 => k.to_uppercase(),
        k => k.to_string(),
    };
    out.push(key);
    out.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        assert!(parse_list("@as []").is_empty());
        let l = parse_list("['/a/', '/b/']\n");
        assert_eq!(l, vec!["/a/", "/b/"]);
        assert_eq!(format_list(&l), "['/a/', '/b/']");
    }

    #[test]
    fn quoting() {
        assert_eq!(
            shell_quote("/home/a/.local/bin/clipr"),
            "/home/a/.local/bin/clipr"
        );
        assert_eq!(shell_quote("/home/a b/clipr"), "'/home/a b/clipr'");
        assert_eq!(shell_quote("/x/it's"), "'/x/it'\\''s'");
    }

    #[test]
    fn pretty_names() {
        assert_eq!(pretty("<Alt>F10"), "Alt+F10");
        assert_eq!(pretty("<Alt>z"), "Alt+Z");
        assert_eq!(pretty("<Control><Shift>s"), "Ctrl+Shift+S");
        assert_eq!(pretty("<Primary>Page_Up"), "Ctrl+PageUp");
        assert_eq!(pretty(""), "None");
    }
}
