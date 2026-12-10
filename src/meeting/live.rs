//! The meeting's Claude agent, lean: Claude Code with its own system prompt instead of the
//! default one, no tools, no MCP servers, no settings (so no hooks or plugins), no slash commands,
//! thinking off. A turn re-reads a few thousand tokens instead of 80k.
//!
//! - It knows the person and their sources (the profile's context), the preparation (briefing
//!   and live context) and the meeting (`meeting-live-prompt.txt`).
//! - A typed question it cannot answer from that, it hands on ([`LOOKUP`]): a one-off run with
//!   the profile's tools ([`lookup`]) answers it into the same card.
//! - The conversation does not grow without end: every [`rotate_every`] a fresh one takes over
//!   (see `run`), told the meeting so far by a [`recap`]: a rolling summary of everything older
//!   than [`window`], the key facts, the cards shown, and the last [`window`] word for word.

use super::*;

const LIVE_PROMPT: &str = include_str!("../meeting-live-prompt.txt");
const RECAP_PROMPT: &str = include_str!("../meeting-recap-prompt.txt");
/// What the agent answers to a typed question that needs a lookup.
pub(super) const LOOKUP: &str = "[NACHSCHLAGEN]";
/// The rolling summary's length.
const SUMMARY_WORDS: usize = 250;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(120);

/// How much of the meeting the agent keeps word for word: 10 minutes
/// (`DICTATE_MEETING_WINDOW`, seconds, to try it on a short recording).
pub(super) fn window() -> Duration {
    std::env::var("DICTATE_MEETING_WINDOW")
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(Duration::from_secs(600), Duration::from_secs)
}

/// How often a fresh conversation takes over: half the window, so the agent sees between one
/// and one and a half windows of the meeting word for word.
pub(super) fn rotate_every() -> Duration {
    window() / 2
}

/// The arguments of a Claude Code run without anything of Claude Code's own: no tools, no MCP
/// servers, no settings files (hooks, plugins), no slash commands, no thinking. Its system
/// prompt is the caller's (`--system-prompt`) or Claude Code's default (when it passes none).
pub(crate) fn bare_args() -> Vec<String> {
    [
        "--tools",
        "",
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{}}"#,
        "--setting-sources",
        "",
        "--disable-slash-commands",
        "--settings",
        r#"{"alwaysThinkingEnabled":false}"#,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Where the lean agent runs: an empty folder of its own (no CLAUDE.md to read), the same every
/// time so "Fortsetzen" finds its session.
pub(super) fn folder() -> PathBuf {
    let dir = std::env::temp_dir().join("dictate-souffleur-live");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The live agent's system prompt: the rules, the person and their sources, their own
/// instructions, the preparation.
pub(super) fn system_prompt(config: &Config, brief: Option<&MeetingBrief>, note: &str) -> String {
    let (language, suggestion) =
        crate::text::pick(("German", "Vorschlag"), ("English", "Suggestion"));
    let mut prompt = crate::prompts::get("live", LIVE_PROMPT)
        .replace("{language}", language)
        .replace("{highlights}", highlights_heading())
        .replace("{suggestion}", suggestion)
        .replace("{lookup}", LOOKUP);
    let note = note.trim();
    if !note.is_empty() {
        prompt.push_str(
            "\n\n=== THE PERSON'S NOTE ON THIS MEETING (it wins over everything below, above all \
             their goal for it) ===\n",
        );
        prompt.push_str(note);
        prompt.push_str("\n=== END OF THE NOTE ===\n");
    }
    let context = crate::profile::current()
        .souffleur
        .context
        .trim()
        .to_string();
    if !context.is_empty() {
        prompt.push_str("\n\nAbout the person and their sources (you have no tools now):\n");
        prompt.push_str(&context);
        prompt.push('\n');
    }
    let material = crate::material::current();
    if !material.is_empty() {
        prompt.push_str("\n\n=== STANDING MATERIAL (the same in every meeting) ===\n");
        prompt.push_str(&material);
        prompt.push_str("\n=== END OF THE STANDING MATERIAL ===\n");
    }
    let extra = config.meeting_instructions.trim();
    if !extra.is_empty() {
        prompt.push_str("\n\nMore instructions from the user:\n");
        prompt.push_str(extra);
        prompt.push('\n');
    }
    match brief {
        Some(brief) => {
            prompt.push_str(if brief.quick {
                "\n\n=== PREPARATION OF THIS MEETING (quick, the full one follows) ===\n"
            } else {
                "\n\n=== PREPARATION OF THIS MEETING ===\n"
            });
            prompt.push_str(&brief::markdown(brief));
            if !brief.live.trim().is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(brief.live.trim());
            }
            prompt.push_str("\n=== END OF THE PREPARATION ===\n");
        }
        None => prompt.push_str(
            "\n\nThis meeting was not prepared: you know only what this prompt and the meeting \
             say.\n",
        ),
    }
    prompt
}

/// The first message of a conversation that takes over: the meeting so far.
pub(super) fn recap(
    started: f64,
    summary: &str,
    highlights: &[String],
    shown: &[String],
    recent: &[String],
) -> String {
    let mut out = format!(
        "[Bisher] {} {}.\n",
        crate::text::pick(
            "Das Meeting läuft seit",
            "The meeting has been running since"
        ),
        clock(started)
    );
    if !summary.trim().is_empty() {
        out.push_str(&format!(
            "\n{}:\n{}\n",
            crate::text::pick(
                "Die früheren Teile, zusammengefasst",
                "The earlier parts, summarised"
            ),
            summary.trim()
        ));
    }
    if !highlights.is_empty() {
        out.push_str(&format!("\n## {}\n", highlights_heading()));
        for h in highlights {
            out.push_str(&format!("- {h}\n"));
        }
    }
    if !shown.is_empty() {
        out.push_str(&format!(
            "\n{}:\n",
            crate::text::pick(
                "Karten, die schon gezeigt wurden (nicht wiederholen)",
                "Cards already shown (do not repeat them)"
            )
        ));
        for s in shown {
            out.push_str(&format!("- {s}\n"));
        }
    }
    if !recent.is_empty() {
        out.push_str(&format!(
            "\n{}:\n",
            crate::text::pick(
                "Die letzten Minuten, wörtlich",
                "The last minutes, word for word"
            )
        ));
        for line in recent {
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    out.push_str(crate::text::pick(
        "\nAntworte nur mit -",
        "\nAnswer only with -",
    ));
    out
}

/// The rolling summary with `lines` worked in (a tool-less run on the meeting's model).
pub(super) fn summarize(config: &Config, summary: &str, lines: &[String]) -> Result<String> {
    let mut input = crate::prompts::get("recap", RECAP_PROMPT)
        .replace("{language}", crate::text::pick("German", "English"))
        .replace("{words}", &SUMMARY_WORDS.to_string());
    input.push_str("\n<summary>\n");
    input.push_str(summary.trim());
    input.push_str("\n</summary>\n\n<transcript>\n");
    for line in lines {
        input.push_str(line.trim_end());
        input.push('\n');
    }
    input.push_str("</transcript>\n");
    let text = ask_without_tools(config, input)?;
    let text = text.trim();
    ensure!(!text.is_empty(), "empty summary");
    Ok(text.to_string())
}

/// A typed question the live agent could not answer without the sources: one run with the
/// profile's tools (the Souffleur's prompt, the preparation and the meeting so far as context),
/// its answer into the question's card.
pub(super) fn lookup(shared: Arc<Shared>, card: usize, question: String, at: f64) {
    std::thread::spawn(move || {
        let config = shared.config.clone();
        let souffleur = crate::profile::current().souffleur.clone();
        let Some(binary) = claude_binary() else {
            return;
        };
        let mut command = Command::new(&binary);
        command
            .args(["-p", "--output-format", "stream-json", "--verbose"])
            .args(["--no-session-persistence"])
            .args(["--model", config.claude_model()])
            .args(["--permission-mode", "dontAsk"])
            .args(["--append-system-prompt", &prompt(&config)])
            .args(["--tools", &souffleur.builtin_tools()])
            .arg("--allowedTools")
            .args(souffleur.read_tools())
            .current_dir(agent_folder(&config))
            .env("MAX_THINKING_TOKENS", "0");
        let mut input = String::new();
        let note = shared.note.lock().unwrap().clone();
        if !note.trim().is_empty() {
            input.push_str("<notiz der person, gilt vor allem anderen>\n");
            input.push_str(note.trim());
            input.push_str("\n</notiz>\n\n");
        }
        if let Some(brief) = shared.brief.lock().unwrap().as_ref() {
            input.push_str("<vorbereitung>\n");
            input.push_str(&brief::markdown(brief));
            input.push_str("\n</vorbereitung>\n\n");
        }
        let path = shared.transcript.lock().unwrap().path.clone();
        if let Ok(text) = std::fs::read_to_string(&path) {
            input.push_str("<meeting>\n");
            input.push_str(without_closing_highlights(&text).trim());
            input.push_str("\n</meeting>\n\n");
        }
        input.push_str(&format!("[Frage] {question}"));
        let started = Instant::now();
        let status = shared.clone();
        let run = brief::run_agent(command, &input, LOOKUP_TIMEOUT, &mut |name, input| {
            let what = activity(name, input);
            status.status(|s| s.activity = what);
        });
        let (found, failed) = match &run {
            Ok(run) if !run.failed => (highlights(cards(&run.text)).0, None),
            Ok(run) => (Vec::new(), Some(run.text.trim().to_string())),
            Err(e) => (Vec::new(), Some(format!("{e:#}"))),
        };
        eprintln!(
            "souffleur: lookup for a question in {:.1} s{}",
            started.elapsed().as_secs_f32(),
            failed
                .as_deref()
                .map(|f| format!(", failed: {f}"))
                .unwrap_or_default()
        );
        let found = match failed {
            Some(why) => vec![(String::new(), format!("Fehler: {why}"))],
            None if found.is_empty() => vec![(String::new(), "Nichts dazu gefunden.".into())],
            None => found,
        };
        for (i, (title, body)) in found.into_iter().enumerate() {
            shared.card(MeetingCard {
                id: if i == 0 {
                    card
                } else {
                    shared.cards.fetch_add(1, Ordering::SeqCst)
                },
                at: if i == 0 { at } else { now() },
                title,
                body,
                question: (i == 0).then(|| question.clone()),
                pending: false,
            });
        }
        shared.status(|s| s.activity = String::new());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_prompt_has_no_placeholders_left() {
        let config = Config::default();
        let prompt = system_prompt(&config, None, "");
        assert!(!prompt.contains('{'), "{prompt}");
        assert!(prompt.contains(LOOKUP));
        let brief = MeetingBrief {
            state: "ready".into(),
            title: "Kennenlernen · Example GmbH".into(),
            sections: vec![crate::protocol::MeetingBriefSection {
                heading: "Auf einen Blick".into(),
                body: "- Großhandel".into(),
            }],
            live: "EINWÄNDE: …".into(),
            ..MeetingBrief::default()
        };
        let prompt = system_prompt(&config, Some(&brief), "Ziel: Termin für den Test");
        assert!(prompt.contains("Example GmbH") && prompt.contains("EINWÄNDE"));
    }

    #[test]
    fn a_recap_carries_the_meeting_so_far() {
        let text = recap(
            0.0,
            "- Example GmbH: 4 Disponenten",
            &["**Fr**: Feldliste".into()],
            &["Einwand: Preis".into()],
            &["[Andere 10:20] Und der Preis?".into()],
        );
        assert!(text.starts_with("[Bisher]"));
        for part in [
            "4 Disponenten",
            "Feldliste",
            "Einwand: Preis",
            "Und der Preis?",
        ] {
            assert!(text.contains(part), "{part}");
        }
        assert!(text.trim_end().ends_with('-'));
    }

    #[test]
    fn bare_runs_load_nothing_of_their_own() {
        let args = bare_args();
        let at = |flag: &str| args.iter().position(|a| a == flag).unwrap();
        assert_eq!(args[at("--tools") + 1], "");
        assert_eq!(args[at("--setting-sources") + 1], "");
        assert!(args.contains(&"--strict-mcp-config".to_string()));
    }
}
