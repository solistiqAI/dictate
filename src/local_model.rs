//! The local model behind `meeting_model = "local"`: which one (the chosen one, or the server's
//! only one), whether the server answers at all, loading it before it is needed, and talking to
//! it. Talks to the server with curl, as the model downloads do: Ollama's own API (`/api/tags`,
//! `/api/chat`), else the OpenAI-style one other servers offer (`/v1/models`,
//! `/v1/chat/completions`). No tools and no thinking: the meeting's turns must be quick.

use crate::text::pick;
use anyhow::{Context, Result, anyhow, bail};
use dictate_core::config::Config;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long Ollama keeps the model loaded after a request: a meeting has pauses.
const KEEP_ALIVE: &str = "30m";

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
    if !config.local_meeting() {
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
    if !config.local_meeting() || config.local_model.trim().is_empty() {
        return;
    }
    let url = format!("{}/api/generate", base(&config.local_url));
    let body = json!({ "model": config.local_model.trim(), "keep_alive": KEEP_ALIVE });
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

/// One answer of the model.
#[derive(Debug, Default)]
pub struct Reply {
    pub text: String,
    /// Prompt tokens the server had to read (Ollama: without the cached prefix), and in all.
    pub prompt_new: u64,
    pub prompt_total: u64,
    pub output: u64,
    pub elapsed: Duration,
}

/// Whether `url` is Ollama (its own API keeps the model loaded and turns thinking off), else an
/// OpenAI-style server.
pub fn is_ollama(url: &str) -> bool {
    get(&format!("{}/api/tags", base(url)))
        .ok()
        .and_then(|body| parse_tags(&body))
        .is_some()
}

/// A chat with the model, streamed: `messages` are `{role, content}` (the first the system
/// prompt), `delta` hears the answer as it is written and ends it early by returning false (the
/// text so far is the answer). Temperature 0, thinking off, at most
/// `max_tokens`; killed after `timeout`.
pub fn chat(
    config: &Config,
    ollama: bool,
    messages: &[Value],
    max_tokens: u32,
    timeout: Duration,
    delta: &mut dyn FnMut(&str) -> bool,
) -> Result<Reply> {
    let model = config.local_model.trim();
    let (url, body) = if ollama {
        (
            format!("{}/api/chat", base(&config.local_url)),
            json!({
                "model": model,
                "messages": messages,
                "stream": true,
                "think": false,
                "keep_alive": KEEP_ALIVE,
                "options": { "temperature": 0, "num_predict": max_tokens },
            }),
        )
    } else {
        (
            format!("{}/v1/chat/completions", base(&config.local_url)),
            json!({
                "model": model,
                "messages": messages,
                "stream": true,
                "stream_options": { "include_usage": true },
                "temperature": 0,
                "max_tokens": max_tokens,
                // llama-server: reuse the prompt's cached prefix, no thinking.
                "cache_prompt": true,
                "chat_template_kwargs": { "enable_thinking": false },
            }),
        )
    };
    let started = Instant::now();
    let mut child = Command::new("curl")
        .args(["-sS", "-N", "--fail-with-body", "-m"])
        .arg(timeout.as_secs().to_string())
        .args(["-X", "POST", "-H", "Content-Type: application/json"])
        .args(["--data-binary", "@-", &url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("curl")?;
    let mut stdin = child.stdin.take().context("curl stdin")?;
    let body = body.to_string();
    std::thread::spawn(move || {
        let _ = stdin.write_all(body.as_bytes());
    });
    let mut errors = child.stderr.take().context("curl stderr")?;
    let stderr = std::thread::spawn(move || {
        let mut out = String::new();
        let _ = errors.read_to_string(&mut out);
        out
    });
    let mut reply = Reply::default();
    let mut other = String::new();
    let output = child.stdout.take().context("curl stdout")?;
    for line in BufReader::new(output).lines().map_while(Result::ok) {
        match parse_chunk(&line) {
            Some(chunk) => {
                if !chunk.text.is_empty() {
                    reply.text.push_str(&chunk.text);
                    if !delta(&chunk.text) {
                        let _ = child.kill();
                        let _ = child.wait();
                        reply.elapsed = started.elapsed();
                        return Ok(reply);
                    }
                }
                if let Some(error) = chunk.error {
                    other = error;
                }
                reply.prompt_new = reply.prompt_new.max(chunk.prompt_new);
                reply.prompt_total = reply.prompt_total.max(chunk.prompt_total);
                reply.output = reply.output.max(chunk.output);
            }
            None if !line.trim().is_empty() && !line.starts_with("data: [DONE]") => {
                other = line.trim().to_string();
            }
            None => {}
        }
    }
    let status = child.wait()?;
    let stderr = stderr.join().unwrap_or_default();
    reply.elapsed = started.elapsed();
    if !status.success() || (reply.text.is_empty() && !other.is_empty()) {
        let why = [other.as_str(), stderr.trim()]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or("failed")
            .to_string();
        bail!("{url}: {}", why.chars().take(300).collect::<String>());
    }
    if reply.prompt_total == 0 {
        reply.prompt_total = reply.prompt_new;
    }
    Ok(reply)
}

/// One question without a conversation (the passes after a meeting): the answer's text.
pub fn ask(config: &Config, input: &str, max_tokens: u32, timeout: Duration) -> Result<String> {
    let ollama = is_ollama(&config.local_url);
    let messages = [json!({ "role": "user", "content": input })];
    let reply = chat(config, ollama, &messages, max_tokens, timeout, &mut |_| {
        true
    })?;
    eprintln!(
        "local model: answered in {:.1} s ({} prompt tokens, {} out)",
        reply.elapsed.as_secs_f32(),
        reply.prompt_total,
        reply.output
    );
    Ok(reply.text)
}

/// What one streamed line carries: Ollama's NDJSON (`{"message":{"content":…},"done":…}`) or an
/// OpenAI-style server-sent event (`data: {"choices":[{"delta":{"content":…}}]}`).
#[derive(Debug, Default, PartialEq)]
struct Chunk {
    text: String,
    prompt_new: u64,
    prompt_total: u64,
    output: u64,
    error: Option<String>,
}

fn parse_chunk(line: &str) -> Option<Chunk> {
    let line = line.trim();
    let json = line.strip_prefix("data:").map_or(line, str::trim);
    let value: Value = serde_json::from_str(json).ok()?;
    let n = |v: &Value| v.as_u64().unwrap_or_default();
    let mut chunk = Chunk::default();
    if let Some(error) = value.get("error") {
        chunk.error = Some(
            error
                .as_str()
                .map(str::to_string)
                .or_else(|| error["message"].as_str().map(str::to_string))
                .unwrap_or_else(|| error.to_string()),
        );
        return Some(chunk);
    }
    if let Some(message) = value.get("message") {
        chunk.text = message["content"].as_str().unwrap_or_default().to_string();
        chunk.prompt_new = n(&value["prompt_eval_count"]);
        chunk.output = n(&value["eval_count"]);
        return Some(chunk);
    }
    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        chunk.text = choices
            .first()
            .and_then(|c| c["delta"]["content"].as_str())
            .unwrap_or_default()
            .to_string();
    }
    let usage = &value["usage"];
    chunk.prompt_total = n(&usage["prompt_tokens"]);
    chunk.output = n(&usage["completion_tokens"]);
    // llama-server: how much of the prompt it read now ("timings.prompt_n").
    chunk.prompt_new = value["timings"]["prompt_n"]
        .as_u64()
        .unwrap_or(chunk.prompt_total);
    Some(chunk)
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
    fn streamed_answers_of_both_kinds() {
        let ollama = parse_chunk(
            r#"{"model":"m","message":{"role":"assistant","content":"Ti"},"done":false}"#,
        )
        .unwrap();
        assert_eq!(ollama.text, "Ti");
        let done = parse_chunk(r#"{"message":{"role":"assistant","content":""},"done":true,"prompt_eval_count":120,"eval_count":40}"#).unwrap();
        assert_eq!((done.prompt_new, done.output), (120, 40));
        let sse =
            parse_chunk(r#"data: {"choices":[{"index":0,"delta":{"content":"-"}}]}"#).unwrap();
        assert_eq!(sse.text, "-");
        let usage = parse_chunk(r#"data: {"choices":[],"usage":{"prompt_tokens":900,"completion_tokens":3},"timings":{"prompt_n":12}}"#).unwrap();
        assert_eq!(
            (usage.prompt_new, usage.prompt_total, usage.output),
            (12, 900, 3)
        );
        let error = parse_chunk(r#"{"error":"model 'x' not found"}"#).unwrap();
        assert_eq!(error.error.as_deref(), Some("model 'x' not found"));
        assert_eq!(parse_chunk("data: [DONE]"), None);
        assert_eq!(parse_chunk(""), None);
    }

    #[test]
    fn claude_models_are_left_alone() {
        let config = Config::default();
        assert_eq!(resolve(&config).unwrap().local_model, "");
    }
}
