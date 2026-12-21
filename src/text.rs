//! Runtime copy store. Every user-facing string lives in `texts.toml`; this
//! module loads the file once at startup, overlays it on the copy embedded in
//! the binary, and fills `{placeholder}` templates.
//!
//! Lookup order for the file:
//!   1. `BRAINROT_TEXTS` environment variable (explicit path)
//!   2. `./texts.toml` in the working directory
//!   3. `<config dir>/brainrot/texts.toml` (the editable installed copy)
//!   4. `texts.toml` next to the executable
//!
//! A missing file is silent (embedded defaults apply). A file that cannot be
//! read or parsed falls back to the embedded defaults and records a warning.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

const EMBEDDED: &str = include_str!("../texts.toml");
const DEFAULT_WARNING_KEY: &str = "errors.texts_unreadable";

struct Store {
    values: HashMap<String, String>,
    warning: Option<String>,
}

static STORE: OnceLock<Store> = OnceLock::new();

fn store() -> &'static Store {
    STORE.get_or_init(load_store)
}

/// Flatten a TOML document into `section.key -> string` (nested tables become
/// `a.b.key`). Arrays of scalars are joined with newlines. Returns an error on
/// malformed TOML instead of panicking.
fn flatten(text: &str) -> Result<HashMap<String, String>, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out = HashMap::new();
    flatten_table("", &table, &mut out);
    Ok(out)
}

fn flatten_table(prefix: &str, table: &toml::Table, out: &mut HashMap<String, String>) {
    for (key, value) in table {
        let full = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            toml::Value::Table(sub) => flatten_table(&full, sub, out),
            other => {
                if let Some(s) = value_to_string(other) {
                    out.insert(full, s);
                }
            }
        }
    }
}

fn value_to_string(v: &toml::Value) -> Option<String> {
    match v {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Integer(n) => Some(n.to_string()),
        toml::Value::Float(n) => Some(n.to_string()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        toml::Value::Datetime(d) => Some(d.to_string()),
        toml::Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(value_to_string(item)?);
            }
            Some(parts.join("\n"))
        }
        toml::Value::Table(_) => None,
    }
}

/// Merge an optional user file over the embedded defaults. `Err` means the
/// user file could not be read or parsed; the store then keeps the defaults
/// and exposes a warning string.
fn build_store(overlay: Option<Result<String, String>>) -> Store {
    let defaults = flatten(EMBEDDED).unwrap_or_default();
    let mut values = defaults.clone();
    let mut warning = None;
    if let Some(result) = overlay {
        match result {
            Ok(text) => match flatten(&text) {
                Ok(user) => values.extend(user),
                Err(e) => warning = Some(warn_text(&defaults, &e)),
            },
            Err(e) => warning = Some(warn_text(&defaults, &e)),
        }
    }
    Store { values, warning }
}

fn warn_text(defaults: &HashMap<String, String>, error: &str) -> String {
    let template = defaults
        .get(DEFAULT_WARNING_KEY)
        .map(String::as_str)
        .unwrap_or(DEFAULT_WARNING_KEY);
    render(template, &[("error", error)])
}

fn env_texts_path() -> Option<PathBuf> {
    let raw = std::env::var("BRAINROT_TEXTS").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn candidate_paths() -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from("texts.toml")];
    let mut push_unique = |path: PathBuf| {
        if !paths.contains(&path) {
            paths.push(path);
        }
    };
    if let Some(config_dir) = dirs::config_dir() {
        push_unique(config_dir.join("brainrot").join("texts.toml"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            push_unique(dir.join("texts.toml"));
        }
    }
    paths
}

fn load_store() -> Store {
    let overlay = if let Some(path) = env_texts_path() {
        Some(std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display())))
    } else {
        candidate_paths()
            .into_iter()
            .find(|p| p.is_file())
            .map(|path| {
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
            })
    };
    build_store(overlay)
}

/// Raw template for `key` (or the key itself when it is not defined anywhere).
pub fn get(key: &'static str) -> &'static str {
    store().values.get(key).map(String::as_str).unwrap_or(key)
}

/// Dynamic-key lookup for keys built at runtime (e.g. demo reels).
pub fn lookup(key: &str) -> Option<&'static str> {
    store().values.get(key).map(String::as_str)
}

/// Fill `{name}` placeholders. Placeholders without a matching argument are
/// left visible so a typo in `texts.toml` is easy to spot.
pub fn render(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('}') {
            let name = &after[..close];
            if let Some((_, value)) = args.iter().find(|(k, _)| *k == name) {
                out.push_str(value);
                rest = &after[close + 1..];
                continue;
            }
        }
        out.push('{');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Look up `key` and fill its placeholders in one step.
pub fn fmt(key: &'static str, args: &[(&str, &str)]) -> String {
    render(get(key), args)
}

/// Look up `key` as a newline-separated list (e.g. help lines, key rows).
pub fn list(key: &'static str) -> Vec<&'static str> {
    let raw = get(key);
    if raw.is_empty() {
        Vec::new()
    } else {
        raw.lines().collect()
    }
}

/// Non-fatal problem encountered while loading the user's `texts.toml`.
pub fn warning() -> Option<&'static str> {
    store().warning.as_deref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_copy_is_complete() {
        let map = flatten(EMBEDDED).expect("embedded texts.toml must parse");
        for key in [
            "branding.name",
            "interface.too_small_title",
            "sidebar.now_playing",
            "playback.status_paused",
            "metadata.untitled_reel",
            "up_next.title",
            "shortcuts.footer_wide",
            "login.title",
            "settings.target_title",
            "errors.feed_empty",
            "dependencies.ytdlp_missing",
            "demo.youtube_1_title",
            "demo.instagram_8_author",
            "help.lines",
            "cli.help",
        ] {
            assert!(map.contains_key(key), "missing key {key}");
        }
    }

    #[test]
    fn flatten_handles_nested_arrays_and_scalars() {
        let map = flatten(
            r#"
            [a]
            one = "x"
            list = ["p", "q"]
            num = 7
            flag = true
            [a.b]
            deep = "y"
            "#,
        )
        .unwrap();
        assert_eq!(map.get("a.one").map(String::as_str), Some("x"));
        assert_eq!(map.get("a.list").map(String::as_str), Some("p\nq"));
        assert_eq!(map.get("a.num").map(String::as_str), Some("7"));
        assert_eq!(map.get("a.flag").map(String::as_str), Some("true"));
        assert_eq!(map.get("a.b.deep").map(String::as_str), Some("y"));
    }

    #[test]
    fn render_fills_known_and_keeps_unknown_placeholders() {
        let args = [("name", "ada"), ("n", "3")];
        assert_eq!(render("hi {name}, x{n}", &args), "hi ada, x3");
        assert_eq!(render("{missing} stays", &args), "{missing} stays");
        assert_eq!(render("no placeholders", &args), "no placeholders");
        assert_eq!(render("{name} and {name}", &args), "ada and ada");
        assert_eq!(render("open { brace", &args), "open { brace");
    }

    #[test]
    fn overlay_wins_and_missing_keys_fall_back() {
        let store = build_store(Some(Ok("[branding]\nname = \"X\"\n".to_string())));
        assert!(store.warning.is_none());
        assert_eq!(
            store.values.get("branding.name").map(String::as_str),
            Some("X")
        );
        let embedded = flatten(EMBEDDED).unwrap();
        assert_eq!(
            store.values.get("interface.dash"),
            embedded.get("interface.dash"),
            "keys absent from the overlay keep embedded copy"
        );
    }

    #[test]
    fn malformed_overlay_falls_back_with_warning() {
        let store = build_store(Some(Ok("[branding\nname = ".to_string())));
        let warning = store.warning.expect("malformed file should warn");
        assert!(warning.contains("texts.toml unreadable"));
        let embedded = flatten(EMBEDDED).unwrap();
        assert_eq!(
            store.values.get("branding.name"),
            embedded.get("branding.name")
        );
    }

    #[test]
    fn unreadable_overlay_falls_back_with_warning() {
        let store = build_store(Some(Err("missing.toml: not found".to_string())));
        let warning = store.warning.expect("unreadable file should warn");
        assert!(warning.contains("missing.toml"));
    }

    #[test]
    fn list_splits_lines() {
        let lines = list("shortcuts.keys_panel");
        assert!(lines.len() >= 8);
        assert!(lines.iter().all(|l| l.contains('|')));
        assert!(lines.iter().any(|l| l.contains("mute")));
    }
}
