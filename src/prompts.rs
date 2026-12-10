//! The Souffleur's prompts: the profile's `[souffleur.prompts]` where it replaces one, else the
//! short built-in one in `src/meeting-*.txt`. The built-in ones keep only what each step needs to
//! work (its role, the answer's form Dictate reads); a profile brings its own wording.

/// The prompt of a step (`profile::PROMPT_PLACEHOLDERS` names the keys).
pub fn get(key: &str, builtin: &str) -> String {
    let profile = crate::profile::current();
    let custom = profile.souffleur.prompts.get(key);
    if custom.trim().is_empty() {
        builtin.to_string()
    } else {
        custom.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The built-in prompts keep every placeholder their step needs.
    #[test]
    fn the_built_in_prompts_keep_their_placeholders() {
        let builtin = [
            ("live", include_str!("meeting-live-prompt.txt")),
            ("recap", include_str!("meeting-recap-prompt.txt")),
            ("prepare", include_str!("meeting-prepare-prompt.txt")),
            ("quick", include_str!("meeting-quick-prompt.txt")),
            ("note", include_str!("meeting-note-prompt.txt")),
            ("material", include_str!("meeting-material-prompt.txt")),
            ("agenda", include_str!("meeting-agenda-prompt.txt")),
            ("follow_up", include_str!("meeting-follow-up-prompt.txt")),
            ("apply", include_str!("meeting-apply-prompt.txt")),
            (
                "live_context",
                include_str!("meeting-live-context-prompt.txt"),
            ),
            ("local", include_str!("meeting-local-prompt.txt")),
            ("local_rules", include_str!("meeting-local-rules.txt")),
            ("summary", include_str!("meeting-summary-prompt.txt")),
            ("meeting", include_str!("meeting-prompt.txt")),
            ("meeting_final", include_str!("meeting-final-prompt.txt")),
        ];
        for (key, needed) in crate::profile::PROMPT_PLACEHOLDERS {
            let (_, text) = builtin.iter().find(|(k, _)| k == key).unwrap();
            for p in *needed {
                assert!(text.contains(p), "{key}: {p}");
            }
        }
        assert_eq!(get("live", "built-in"), "built-in");
    }
}
