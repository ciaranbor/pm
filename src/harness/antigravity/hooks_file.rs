//! agy's `hooks.json`: a top-level key per named hook, each holding events
//! with flat lists of commands (`{"pm": {"Stop": [{type, command,
//! timeout}]}}`). pm owns the hook named [`NAME`] outright and reads and
//! edits it through the nested `{"hooks": {event: [{"hooks": [...]}]}}`
//! view the other harnesses' files have, one entry per command; every other
//! named hook is the user's and is left as it is.

use serde_json::{Map, Value, json};

/// The named hook pm owns.
pub(in crate::harness) const NAME: &str = "pm";

/// `file`'s pm hook in the nested view.
pub(in crate::harness) fn view(file: &Value) -> Value {
    let events: Map<String, Value> = file
        .get(NAME)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(event, commands)| {
            let entries: Vec<Value> = commands
                .as_array()?
                .iter()
                .map(|command| json!({"hooks": [command]}))
                .collect();
            Some((event.clone(), Value::Array(entries)))
        })
        .collect();
    json!({ "hooks": events })
}

/// `file` with its pm hook replaced by `view`'s commands, flattened; its
/// other keys, and any of the pm hook's that is not an event, kept.
pub(in crate::harness) fn merge(mut file: Value, view: &Value) -> Value {
    let Some(fields) = file.as_object_mut() else {
        return file;
    };
    let mut hook: Map<String, Value> = fields
        .get(NAME)
        .and_then(Value::as_object)
        .map(|old| {
            old.iter()
                .filter(|(_, v)| !v.is_array())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    for (event, entries) in view
        .get("hooks")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let commands: Vec<Value> = entries
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|entry| {
                entry
                    .get("hooks")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            })
            .collect();
        hook.insert(event.clone(), Value::Array(commands));
    }
    fields.insert(NAME.to_string(), Value::Object(hook));
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_view_round_trips_and_leaves_other_hooks_alone() {
        let file = json!({
            "mine": {"Stop": [{"type": "command", "command": "echo mine"}]},
            "pm": {
                "enabled": true,
                "Stop": [{"type": "command", "command": "pm harness hooks stop antigravity"}],
            },
        });
        let mut nested = view(&file);
        assert_eq!(
            nested,
            json!({"hooks": {"Stop": [{"hooks": [
                {"type": "command", "command": "pm harness hooks stop antigravity"}
            ]}]}})
        );
        nested["hooks"]["PreInvocation"] = json!([{"hooks": [{"command": "start"}]}]);
        let merged = merge(file.clone(), &nested);
        assert_eq!(merged["mine"], file["mine"]);
        assert_eq!(merged["pm"]["enabled"], json!(true));
        assert_eq!(merged["pm"]["PreInvocation"], json!([{"command": "start"}]));
        assert_eq!(merged["pm"]["Stop"], file["pm"]["Stop"]);
        assert_eq!(view(&merged), nested);
    }

    #[test]
    fn a_file_without_pm_views_empty() {
        assert_eq!(view(&json!({"mine": {}})), json!({"hooks": {}}));
        let merged = merge(json!({}), &json!({"hooks": {"Stop": [{"hooks": [1]}]}}));
        assert_eq!(merged, json!({"pm": {"Stop": [1]}}));
    }
}
