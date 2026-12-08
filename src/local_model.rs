//! The local model behind `meeting_model = "local"`: which one (the chosen one, or the server's
//! only one), whether the server answers at all, and loading it before it is needed. Talks to the
//! server with curl, as the model downloads do: Ollama's `/api/tags`, else the OpenAI-style
//! `/v1/models` other servers offer.

use crate::text::pick;
use anyhow::{Result, anyhow, bail};
use dictate_core::config::{Config, LOCAL};
use std::process::Command;

/// The models the server at `url` offers, by name. Err: it does not answer.
pub fn models(url: &str) -> Result<Vec<String>> {
    let base = base(url);
    if let Ok(body) = get(&format!("{base}/api/tags"))
        && let Some(list) = parse_tags(&body)
    {
        return Ok(list);
    }
    let body = get(&format!("{base}/v1/models"))?;
    parse_v1(&body).ok_or_else(|| anyhow!("{base}/v1/models: no model list"))
}

/// `config` with `local_model` filled in when the meeting runs locally: the chosen model when the
/// server has it, else the server's only one. Err: a sentence for the panel that says what is
/// missing and how to fix it. Unchanged for a Claude model.
pub fn resolve(config: &Config) -> Result<Config> {
    if config.meeting_model.trim() != LOCAL {
        return Ok(config.clone());
    }
    let url = config.local_url.trim();
    let list = models(url).map_err(|e| {
        eprintln!("local model: {e:#}");
        anyhow!(
            "{}",
            pick(
                format!(
                    "Das lokale Modell antwortet nicht ({url}). Läuft der Server? Bei Ollama: `brew services start ollama`. Oder in Einstellungen → Souffleur ein Claude-Modell wählen."
                ),
                format!(
                    "The local model does not answer ({url}). Is the server running? For Ollama: `brew services start ollama`. Or choose a Claude model in Settings → Souffleur."
                ),
            )
        )
    })?;
    let model = choose(&config.local_model, &list)?;
    let mut config = config.clone();
    config.local_model = model;
    Ok(config)
}

/// The model to use from the server's `list`: `chosen` when it is there ("name" matches
/// "name:latest" too), else the only one.
fn choose(chosen: &str, list: &[String]) -> Result<String> {
    let chosen = chosen.trim();
    if !chosen.is_empty() {
        if let Some(found) = list
            .iter()
            .find(|m| *m == chosen || **m == format!("{chosen}:latest"))
        {
            return Ok(found.clone());
        }
        bail!(
            "{}",
            pick(
                format!(
                    "Das Modell „{chosen}“ gibt es auf dem lokalen Server nicht (da: {}). In Einstellungen → Souffleur ein anderes wählen, oder laden: `ollama pull {chosen}`.",
                    names(list)
                ),
                format!(
                    "The local server has no model \"{chosen}\" (it has: {}). Choose another in Settings → Souffleur, or get it: `ollama pull {chosen}`.",
                    names(list)
                ),
            )
        );
    }
    match list {
        [] => bail!(
            "{}",
            pick(
                "Der lokale Server hat noch kein Modell. Eins laden, z. B. `ollama pull gpt-oss:20b`.",
                "The local server has no model yet. Get one, e.g. `ollama pull gpt-oss:20b`.",
            )
        ),
        [only] => Ok(only.clone()),
        _ => bail!(
            "{}",
            pick(
                format!(
                    "Der lokale Server hat mehrere Modelle ({}). In Einstellungen → Souffleur eins wählen.",
                    names(list)
                ),
                format!(
                    "The local server has several models ({}). Choose one in Settings → Souffleur.",
                    names(list)
                ),
            )
        ),
    }
}

fn names(list: &[String]) -> String {
    if list.is_empty() {
        "–".into()
    } else {
        list.join(", ")
    }
}

/// Loads the model in the background so the first answer does not wait for it (a cold start
/// takes seconds to minutes): Ollama loads it on an empty request and keeps it for 30 minutes.
/// Other servers ignore or refuse it; nothing depends on it.
pub fn warm_up(config: &Config) {
    if config.meeting_model.trim() != LOCAL || config.local_model.trim().is_empty() {
        return;
    }
    let url = format!("{}/api/generate", base(&config.local_url));
    let body = serde_json::json!({ "model": config.local_model.trim(), "keep_alive": "30m" });
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let out = Command::new("curl")
            .args([
                "-sS",
                "-m",
                "300",
                "-X",
                "POST",
                "-H",
                "Content-Type: application/json",
            ])
            .args(["--data", &body.to_string(), &url])
            .output();
        match out {
            Ok(o) if o.status.success() => eprintln!(
                "local model: loaded in {:.1} s",
                started.elapsed().as_secs_f32()
            ),
            Ok(o) => eprintln!(
                "local model: warm-up: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            Err(e) => eprintln!("local model: warm-up: {e}"),
        }
    });
}

fn base(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

fn get(url: &str) -> Result<String> {
    let out = Command::new("curl")
        .args(["-sS", "--fail", "-m", "3", url])
        .output()
        .map_err(|e| anyhow!("curl: {e}"))?;
    if !out.status.success() {
        bail!("{url}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Ollama's `{"models": [{"name": …}]}`.
fn parse_tags(body: &str) -> Option<Vec<String>> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let list = value.get("models")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|m| m.get("name").and_then(|n| n.as_str()))
            .map(str::to_string)
            .collect(),
    )
}

/// OpenAI-style `{"data": [{"id": …}]}`.
fn parse_v1(body: &str) -> Option<Vec<String>> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let list = value.get("data")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|m| m.get("id").and_then(|n| n.as_str()))
            .map(str::to_string)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_lists_of_both_kinds() {
        assert_eq!(
            parse_tags(r#"{"models":[{"name":"gpt-oss:20b","size":1},{"name":"qwen3:8b"}]}"#),
            Some(vec!["gpt-oss:20b".to_string(), "qwen3:8b".to_string()])
        );
        assert_eq!(
            parse_v1(r#"{"object":"list","data":[{"id":"gpt-oss:20b"}]}"#),
            Some(vec!["gpt-oss:20b".to_string()])
        );
        assert_eq!(parse_tags("not json"), None);
        assert_eq!(parse_tags(r#"{"error":"x"}"#), None);
    }

    #[test]
    fn the_chosen_model_or_the_only_one() {
        let one = vec!["gpt-oss:20b".to_string()];
        let two = vec!["gpt-oss:20b".to_string(), "llama3:latest".to_string()];
        assert_eq!(choose("", &one).unwrap(), "gpt-oss:20b");
        assert_eq!(choose(" gpt-oss:20b ", &two).unwrap(), "gpt-oss:20b");
        assert_eq!(choose("llama3", &two).unwrap(), "llama3:latest");
        assert!(choose("", &two).is_err());
        assert!(choose("", &[]).is_err());
        assert!(choose("mistral", &one).is_err());
    }

    #[test]
    fn claude_models_are_left_alone() {
        let config = Config::default();
        assert_eq!(resolve(&config).unwrap().local_model, "");
    }
}
