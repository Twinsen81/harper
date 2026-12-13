use super::*;
use std::collections::HashMap;

/// Routes by the captured editor's bundle ID. Only a missing registration selects
/// the fallback; a handler error must never trigger a second edit.
pub struct RoutingTextHandler {
    handlers: HashMap<&'static str, Box<dyn TextHandler>>,
    fallback: Box<dyn TextHandler>,
    log: Option<crate::suggestion_log::SuggestionLog>,
}
impl Default for RoutingTextHandler {
    fn default() -> Self {
        let mut handlers: HashMap<_, Box<dyn TextHandler>> = HashMap::new();
        handlers.insert("com.hnc.Discord", Box::new(DiscordTextHandler));
        Self {
            handlers,
            fallback: Box::new(DefaultTextHandler),
            log: None,
        }
    }
}
impl RoutingTextHandler {
    pub fn with_log(mut self, log: crate::suggestion_log::SuggestionLog) -> Self {
        self.log = Some(log);
        self
    }
    fn handler(&self, id: &str) -> &dyn TextHandler {
        self.handlers.get(id).unwrap_or(&self.fallback).as_ref()
    }
}
impl TextHandler for RoutingTextHandler {
    fn read_text(&self, target: &TextTarget) -> TextResult<String> {
        self.handler(&target.bundle_id).read_text(target)
    }
    fn write_text(
        &self,
        target: &TextTarget,
        snapshot: &str,
        span: Span<char>,
        suggestion: &Suggestion,
    ) -> TextResult<()> {
        let started = std::time::Instant::now();
        let write_id = self.log.as_ref().and_then(|log| log.trace("write_started", || {
            let plan = super::edit::plan_edit(snapshot, snapshot, span, suggestion);
            serde_json::json!({"app": target.bundle_id, "pid": target.pid,
                "preview_apply": crate::preview_diagnostics::current(),
                "text_id": crate::suggestion_log::text_id(snapshot), "snapshot": snapshot,
                "span": {"start": span.start, "end": span.end}, "suggestion": suggestion.to_string(),
                "planned_range_utf16": plan.as_ref().map(|plan| [plan.range.location, plan.range.length]),
                "replacement": plan.as_ref().map(|plan| &plan.text),
            })
        }));
        let result = self
            .handler(&target.bundle_id)
            .write_text(target, snapshot, span, suggestion);
        if let Some(log) = &self.log {
            log.trace("write_finished", || serde_json::json!({"app": target.bundle_id, "write_id": write_id,
                "preview_apply": crate::preview_diagnostics::current(),
                "duration_us": started.elapsed().as_micros(), "success": result.is_ok(),
                "error": result.as_ref().err().map(ToString::to_string), "completion": "handler_returned",
            }));
        }
        result
    }
    fn has_only_text(&self, target: &TextTarget, snapshot: &str, span: Span<char>) -> bool {
        self.handler(&target.bundle_id)
            .has_only_text(target, snapshot, span)
    }

    fn record_confirmation(
        &self,
        target: &TextTarget,
        expected: &str,
        observed: &str,
        elapsed: std::time::Duration,
        matched: bool,
    ) {
        if let Some(log) = &self.log {
            log.trace("write_confirmation", || {
                serde_json::json!({
                    "app": target.bundle_id, "pid": target.pid,
                "preview_apply": crate::preview_diagnostics::current(),
                    "expected": expected, "observed": observed, "matched": matched,
                    "smart_quotes": matched && expected != observed,
                    "duration_us": elapsed.as_micros(),
                })
            });
        }
    }
}
