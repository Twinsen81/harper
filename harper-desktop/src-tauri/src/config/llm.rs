use harper_llm::LlmConfig;
use serde::{Deserialize, Serialize};

/// PROTOTYPE: settings of the local LLM check (see [`harper_llm`]).
///
/// The fields of [`LlmConfig`] are shared with `harper-ls`. The other fields are used only
/// by Harper Desktop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LlmSettings {
    #[serde(flatten)]
    pub check: LlmConfig,
    /// The LLM check starts only after the text has not changed for this time.
    /// Harper's own rules do not wait for it.
    pub idle_ms: u64,
    /// Save a local log of the suggestions and the user's actions (see
    /// [`crate::suggestion_log`]). The log has the user's text in plain text.
    pub suggestion_log: bool,
    /// PROTOTYPE: the experiment "LLM finds all errors" (see [`crate::llm_only`]). While the
    /// LLM check is on and reachable, Harper's rules make no lints in the highlighter. An old
    /// config without this field gets `true`.
    pub llm_only: bool,
    /// Start LM Studio's server for the default local endpoint before warming the model.
    /// Missing fields in older settings keep this on.
    pub auto_start_server: bool,
}

impl Default for LlmSettings {
    fn default() -> Self {
        Self {
            check: LlmConfig {
                // Chat messages (Slack, Messages) often have no final period.
                complete_sentences_only: false,
                ..LlmConfig::default()
            },
            idle_ms: 1500,
            suggestion_log: false,
            llm_only: true,
            auto_start_server: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LlmSettings;

    #[test]
    fn serializes_flat_camel_case_keys() {
        let value = serde_json::to_value(LlmSettings::default()).unwrap();

        assert_eq!(value["enabled"], false);
        assert_eq!(value["idleMs"], 1500);
        assert_eq!(value["completeSentencesOnly"], false);
        assert_eq!(value["suggestionLog"], false);
        assert_eq!(value["llmOnly"], true);
        assert_eq!(value["proofreading"], false);
        assert_eq!(value["autoStartServer"], true);
        assert!(value.get("check").is_none());
    }

    #[test]
    fn round_trips() {
        let mut settings = LlmSettings::default();
        settings.check.enabled = true;
        settings.check.model = "google/gemma-4-26b-a4b".to_owned();
        settings.idle_ms = 900;
        settings.suggestion_log = true;
        settings.llm_only = false;
        settings.auto_start_server = false;

        let serialized = serde_json::to_string(&settings).unwrap();

        assert_eq!(
            serde_json::from_str::<LlmSettings>(&serialized).unwrap(),
            settings
        );
    }

    #[test]
    fn settings_without_the_suggestion_log_key_keep_it_off() {
        let settings: LlmSettings = serde_json::from_str("{\"enabled\": true}").unwrap();

        assert!(settings.check.enabled);
        assert!(!settings.suggestion_log);
    }

    #[test]
    fn settings_without_the_llm_only_key_turn_it_on() {
        let settings: LlmSettings =
            serde_json::from_str("{\"enabled\": true, \"suggestionLog\": true}").unwrap();

        assert!(settings.llm_only);
    }

    #[test]
    fn existing_settings_get_server_startup_on_but_explicit_off_is_kept() {
        let old: LlmSettings = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert!(old.auto_start_server);
        let off: LlmSettings =
            serde_json::from_str(r#"{"enabled":true,"autoStartServer":false}"#).unwrap();
        assert!(!off.auto_start_server);
    }

    #[test]
    fn llm_only_off_is_kept() {
        let settings: LlmSettings = serde_json::from_str("{\"llmOnly\": false}").unwrap();

        assert!(!settings.llm_only);
    }
}
