//! The meeting's agent on the local model (`meeting_model = "local"`): no Claude Code and no
//! tools, one chat with the local server.
//!
//! - The system prompt is the stable prefix the server keeps cached: `meeting-local-prompt.txt`,
//!   the person's instructions, the live context the preparation wrote on Claude (what matters
//!   for this meeting, compact), and `meeting-local-rules.txt` last (small models follow what
//!   comes last). It changes once at most, when the preparation gets ready mid-meeting.
//! - After it, a rolling window of the transcript and the model's own answers: past
//!   [`WINDOW_CHARS`] the oldest go down to [`KEEP_CHARS`], and the pinned key facts stand in
//!   for them.
//! - Small models give far too many cards: one only every [`CARD_GAP`] (a typed question always
//!   gets its answer), none with a title already shown.
//!
//! It feeds the same `draft` / `finish_turn` as the Claude agent, so the panel cannot tell.

use super::*;

const LOCAL_PROMPT: &str = include_str!("../meeting-local-prompt.txt");
const LOCAL_RULES: &str = include_str!("../meeting-local-rules.txt");
/// The chat after the system prompt, in characters (about 3.5 per token in German): ~6000
/// tokens before it is cut back to ~3000.
const WINDOW_CHARS: usize = 21_000;
const KEEP_CHARS: usize = 10_500;
/// At least this long between two cards of the model's own.
const CARD_GAP: Duration = Duration::from_secs(60);
const MAX_TOKENS: u32 = 500;
const TURN_TIMEOUT: Duration = Duration::from_secs(120);

enum Message {
    /// A turn: what to send, and a new context first (the preparation got ready).
    Turn {
        text: String,
        context: Option<String>,
    },
}

pub(super) struct LocalAgent {
    sender: Sender<Message>,
}

impl LocalAgent {
    /// The agent with `context` (the preparation's live context), or none yet.
    pub(super) fn start(config: &Config, shared: Arc<Shared>, context: Option<String>) -> Self {
        let (sender, receiver) = mpsc::channel();
        let config = config.clone();
        std::thread::Builder::new()
            .name("souffleur-local".into())
            .spawn(move || work(config, shared, context, receiver))
            .expect("spawn");
        LocalAgent { sender }
    }

    pub(super) fn send(&self, text: &str) -> Result<()> {
        self.turn(text, None)
    }

    /// A new context, then `text` as a turn of its own.
    pub(super) fn turn(&self, text: &str, context: Option<String>) -> Result<()> {
        self.sender
            .send(Message::Turn {
                text: text.to_string(),
                context,
            })
            .map_err(|_| anyhow!("local agent ended"))
    }
}

/// The system prompt: the rules, the person's instructions, the context, the decision rules.
pub(super) fn system_prompt(config: &Config, context: Option<&str>) -> String {
    let (language, suggestion) =
        crate::text::pick(("German", "Vorschlag"), ("English", "Suggestion"));
    let mut prompt = crate::prompts::get("local", LOCAL_PROMPT)
        .replace("{language}", language)
        .replace("{highlights}", highlights_heading())
        .replace("{suggestion}", suggestion);
    let extra = config.meeting_instructions.trim();
    if !extra.is_empty() {
        prompt.push_str("\nMore instructions from the user:\n");
        prompt.push_str(extra);
        prompt.push('\n');
    }
    match context.map(str::trim).filter(|c| !c.is_empty()) {
        Some(context) => {
            prompt.push_str("\n=== CONTEXT (prepared before the meeting) ===\n");
            prompt.push_str(context);
            prompt.push_str("\n=== END OF CONTEXT ===\n\n");
        }
        None => prompt.push_str(
            "\nNo context was prepared for this meeting: you know nothing beyond the transcript. \
             Give no cards; keep the key facts, and answer a [Frage] in one line.\n\n",
        ),
    }
    prompt.push_str(
        &crate::prompts::get("local_rules", LOCAL_RULES)
            .replace("{highlights}", highlights_heading()),
    );
    prompt
}

struct Chat {
    /// (role, text) after the system prompt.
    messages: Vec<(&'static str, String)>,
    /// The next user message starts with the pinned key facts (older lines were dropped, or
    /// the meeting goes on after a pause).
    recap: bool,
    last_card: Option<Instant>,
    titles: Vec<String>,
}

impl Chat {
    fn chars(&self) -> usize {
        self.messages.iter().map(|(_, t)| t.len()).sum()
    }

    /// Past the window: the oldest exchanges go, down to KEEP_CHARS, starting with the person.
    fn trim(&mut self) {
        if self.chars() <= WINDOW_CHARS {
            return;
        }
        while self.chars() > KEEP_CHARS && !self.messages.is_empty() {
            self.messages.remove(0);
        }
        while self
            .messages
            .first()
            .is_some_and(|(role, _)| *role != "user")
        {
            self.messages.remove(0);
        }
        self.recap = true;
    }
}

fn work(config: Config, shared: Arc<Shared>, context: Option<String>, receiver: Receiver<Message>) {
    let ollama = crate::local_model::is_ollama(&config.local_url);
    let mut system = system_prompt(&config, context.as_deref());
    eprintln!(
        "souffleur: local agent {} at {} ({}), context {} characters",
        config.local_model,
        config.local_url,
        if ollama { "Ollama" } else { "OpenAI API" },
        system.len()
    );
    let mut chat = Chat {
        messages: Vec::new(),
        recap: !shared.highlights.lock().unwrap().is_empty(),
        last_card: None,
        titles: Vec::new(),
    };
    for message in receiver {
        let Message::Turn { text, context } = message;
        if let Some(context) = context {
            system = system_prompt(&config, Some(&context));
            eprintln!(
                "souffleur: local agent got its context, {} characters",
                system.len()
            );
        }
        if shared.stopping.load(Ordering::SeqCst) {
            break;
        }
        turn(&config, ollama, &shared, &system, &mut chat, &text);
    }
}

fn turn(
    config: &Config,
    ollama: bool,
    shared: &Arc<Shared>,
    system: &str,
    chat: &mut Chat,
    text: &str,
) {
    let front = match shared.turns.lock().unwrap().front() {
        Some(Turn::Warmup) => "warmup",
        Some(Turn::Brief) => "brief",
        Some(Turn::Ask { .. }) => "ask",
        _ => "listen",
    };
    // The warm-up and a new context only load the prompt into the server's cache.
    let loading = matches!(front, "warmup" | "brief");
    let ask = front == "ask";
    let quiet = !ask && chat.last_card.is_some_and(|at| at.elapsed() < CARD_GAP);
    chat.trim();
    let mut user = text.to_string();
    if chat.recap && !loading {
        let list = shared.highlights.lock().unwrap().clone();
        if !list.is_empty() {
            let mut recap = format!(
                "[{}]\n## {}\n",
                crate::text::pick(
                    "Bisher im Meeting, frühere Zeilen ausgeblendet",
                    "The meeting so far, earlier lines left out"
                ),
                highlights_heading()
            );
            for l in &list {
                recap.push_str(&format!("- {l}\n"));
            }
            user = format!("{recap}\n{user}");
        }
        chat.recap = false;
    }
    let mut messages = vec![json!({"role": "system", "content": system})];
    if !loading {
        for (role, content) in &chat.messages {
            messages.push(json!({"role": role, "content": content}));
        }
    }
    messages.push(json!({"role": "user", "content": user}));
    let mut written = String::new();
    let reply = crate::local_model::chat(
        config,
        ollama,
        &messages,
        if loading { 8 } else { MAX_TOKENS },
        TURN_TIMEOUT,
        &mut |delta| {
            written.push_str(delta);
            if loading {
                return true;
            }
            if quiet {
                // A card it may not show yet: stop it there, the next lines are waiting.
                return !starts_a_card(&written);
            }
            draft(shared, delta);
            true
        },
    );
    let reply = match reply {
        Ok(reply) => reply,
        Err(e) => {
            eprintln!("souffleur: local agent: {e:#}");
            finish_turn(
                shared,
                &json!({"result": format!("{e:#}"), "is_error": true, "subtype": "error"}),
            );
            return;
        }
    };
    let answer = if loading {
        "-".to_string()
    } else {
        keep(&reply.text, quiet && !ask, &chat.titles)
    };
    let (shown, _) = highlights(cards(&answer));
    if !shown.is_empty() && !ask {
        chat.last_card = Some(Instant::now());
    }
    chat.titles.extend(
        shown
            .iter()
            .map(|(t, _)| t.to_lowercase())
            .filter(|t| !t.is_empty()),
    );
    if !loading {
        chat.messages.push(("user", user));
        chat.messages.push(("assistant", answer.clone()));
    }
    eprintln!(
        "souffleur: local turn {:.1} s, prompt {} new of {}, out {}{}",
        reply.elapsed.as_secs_f32(),
        reply.prompt_new,
        reply.prompt_total,
        reply.output,
        if quiet && answer != reply.text.trim() {
            ", cards held back (too soon after the last)"
        } else {
            ""
        }
    );
    finish_turn(
        shared,
        &json!({
            "result": answer,
            "subtype": "success",
            "duration_ms": reply.elapsed.as_millis() as u64,
            "usage": {
                "input_tokens": reply.prompt_new,
                "cache_read_input_tokens": reply.prompt_total.saturating_sub(reply.prompt_new),
                "output_tokens": reply.output,
            },
        }),
    );
}

/// Whether an answer begins with a card (a heading other than the key facts, written far enough
/// to tell).
fn starts_a_card(text: &str) -> bool {
    let first = text.trim_start();
    let Some(line) = first.lines().next().filter(|_| first.contains('\n')) else {
        return false;
    };
    let title = line.trim_start_matches('#').trim();
    line.starts_with('#') && !title.is_empty() && !is_highlights(title)
}

/// What of the model's answer is shown: without cards when `quiet`, never a card whose title
/// was shown before; the key facts always. "-" when nothing is left.
fn keep(answer: &str, quiet: bool, titles: &[String]) -> String {
    let (found, list) = highlights(cards(answer));
    let mut out = String::new();
    if !quiet {
        for (title, body) in found {
            if !title.is_empty() && titles.contains(&title.to_lowercase()) {
                continue;
            }
            if title.is_empty() && body.is_empty() {
                continue;
            }
            if !title.is_empty() {
                out.push_str(&format!("## {title}\n"));
            }
            out.push_str(&format!("{body}\n\n"));
        }
    }
    if let Some(list) = list.filter(|l| !l.is_empty()) {
        out.push_str(&format!("## {}\n", highlights_heading()));
        for l in list {
            out.push_str(&format!("- {l}\n"));
        }
    }
    let out = out.trim().to_string();
    if out.is_empty() { "-".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_wait_their_turn_and_come_once() {
        let answer = format!(
            "## Termin verschoben\n- neu am **5.11.**\n\n## Preis\n- 2 Euro\n\n## {}\n- **5.11.** Termin",
            highlights_heading()
        );
        let all = keep(&answer, false, &[]);
        assert!(all.contains("## Termin verschoben") && all.contains("## Preis"));
        let once = keep(&answer, false, &["preis".into()]);
        assert!(once.contains("## Termin verschoben") && !once.contains("## Preis"));
        let quiet = keep(&answer, true, &[]);
        assert!(!quiet.contains("Termin verschoben"));
        assert!(quiet.starts_with(&format!("## {}", highlights_heading())));
        assert_eq!(keep("-", false, &[]), "-");
        assert_eq!(keep("## Preis\n- 2 Euro", true, &[]), "-");
    }

    #[test]
    fn a_card_is_told_from_the_key_facts_once_its_title_is_written() {
        assert!(!starts_a_card("## Einw"));
        assert!(starts_a_card("## Einwand: Preis\n"));
        assert!(!starts_a_card(&format!("## {}\n- a", highlights_heading())));
        assert!(!starts_a_card("-"));
        assert!(!starts_a_card("-\n"));
    }

    #[test]
    fn the_window_keeps_the_newest_and_starts_with_the_person() {
        let mut chat = Chat {
            messages: Vec::new(),
            recap: false,
            last_card: None,
            titles: Vec::new(),
        };
        for i in 0..40 {
            chat.messages
                .push(("user", format!("{i} {}", "x".repeat(600))));
            chat.messages.push(("assistant", "-".into()));
        }
        chat.trim();
        assert!(chat.chars() <= KEEP_CHARS);
        assert_eq!(chat.messages[0].0, "user");
        assert!(chat.messages.last().unwrap().1 == "-");
        assert!(chat.recap);
    }

    #[test]
    fn the_context_comes_before_the_rules() {
        let config = Config::default();
        let with = system_prompt(&config, Some("Kunde: Example GmbH"));
        let context = with.find("Example GmbH").unwrap();
        assert!(context < with.find("Speak only when").unwrap());
        let without = system_prompt(&config, None);
        assert!(without.contains("No context was prepared"));
        assert!(!without.contains("{highlights}"));
    }
}
