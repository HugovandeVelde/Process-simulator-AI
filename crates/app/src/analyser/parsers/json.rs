use anyhow::Result;
use serde_json::Value;

use crate::analyser::types::{DetectedFormat, ParsedProcess};
use simulator_domain::model::ProcessElement;

fn push_unique<T: PartialEq>(items: &mut Vec<T>, value: T) {
    if !items.contains(&value) {
        items.push(value);
    }
}

fn classify_type(type_name: &str) -> Option<&'static str> {
    let lower = type_name.to_ascii_lowercase();
    if lower.contains("task") || lower.contains("activity") || lower.contains("step") {
        Some("task")
    } else if lower.contains("gateway") || lower.contains("decision") {
        Some("gateway")
    } else if lower.contains("event") {
        Some("event")
    } else {
        None
    }
}

fn visit_value(value: &Value, path: Option<&str>, parsed: &mut ParsedProcess) {
    match value {
        Value::Object(map) => visit_object(map, path, parsed),
        Value::Array(items) => visit_array(items, path, parsed),
        Value::String(text) => visit_string(text, path, parsed),
        _ => {}
    }
}

fn normalized_name(map: &serde_json::Map<String, Value>) -> Option<&str> {
    map.get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn normalized_type(map: &serde_json::Map<String, Value>) -> Option<&str> {
    map.get("type")
        .and_then(Value::as_str)
        .or_else(|| map.get("kind").and_then(Value::as_str))
}

fn push_typed_element(parsed: &mut ParsedProcess, kind: &str, name: &str, element_type: &str) {
    let element = ProcessElement {
        name: name.to_string(),
        element_type: element_type.to_string(),
    };
    match kind {
        "task" => push_unique(&mut parsed.tasks, element),
        "gateway" => push_unique(&mut parsed.gateways, element),
        "event" => push_unique(&mut parsed.events, element),
        _ => {}
    }
}

fn scope_kind(scope: &str) -> &'static str {
    if scope.contains("participant") || scope.contains("actor") || scope.contains("role") {
        "participant"
    } else if scope.contains("lane") || scope.contains("pool") {
        "lane"
    } else if scope.contains("data") {
        "data"
    } else if scope.contains("task") || scope.contains("activity") || scope.contains("step") {
        "task"
    } else {
        "other"
    }
}

fn push_scoped_text(parsed: &mut ParsedProcess, scope: &str, value: &str) {
    match scope_kind(scope) {
        "participant" => push_unique(&mut parsed.participants, value.to_string()),
        "lane" => push_unique(&mut parsed.pools_and_lanes, value.to_string()),
        "data" => push_unique(&mut parsed.data_objects, value.to_string()),
        "task" => push_unique(
            &mut parsed.tasks,
            ProcessElement {
                name: value.to_string(),
                element_type: "task".to_string(),
            },
        ),
        _ => {}
    }
}

fn visit_object(
    map: &serde_json::Map<String, Value>,
    path: Option<&str>,
    parsed: &mut ParsedProcess,
) {
    let name = normalized_name(map);
    let raw_type = normalized_type(map);

    if let (Some(name), Some(raw_type)) = (name, raw_type) {
        if let Some(kind) = classify_type(raw_type) {
            push_typed_element(parsed, kind, name, raw_type);
        }
    }

    push_flow_if_present(map, parsed);
    push_scoped_name_if_present(name, path, parsed);

    for (key, child) in map {
        visit_value(child, Some(key), parsed);
    }
}

fn push_flow_if_present(map: &serde_json::Map<String, Value>, parsed: &mut ParsedProcess) {
    if let (Some(source), Some(target)) = (
        map.get("sourceRef").and_then(Value::as_str),
        map.get("targetRef").and_then(Value::as_str),
    ) {
        push_unique(&mut parsed.flows, format!("{source} → {target}"));
    }
}

fn push_scoped_name_if_present(name: Option<&str>, path: Option<&str>, parsed: &mut ParsedProcess) {
    let Some(scope) = path else {
        return;
    };
    let Some(name) = name else {
        return;
    };
    push_scoped_text(parsed, &scope.to_ascii_lowercase(), name);
}

fn visit_array(items: &[Value], path: Option<&str>, parsed: &mut ParsedProcess) {
    for item in items {
        visit_value(item, path, parsed);
    }
}

fn visit_string(text: &str, path: Option<&str>, parsed: &mut ParsedProcess) {
    let Some(scope) = path else {
        return;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    push_scoped_text(parsed, &scope.to_ascii_lowercase(), trimmed);
}

pub fn parse(filename: &str, content: &str, detected: &DetectedFormat) -> Result<ParsedProcess> {
    let value: Value = serde_json::from_str(content)?;
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .or_else(|| value.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| {
            filename
                .rsplit_once('/')
                .map(|(_, base)| base)
                .unwrap_or(filename)
                .rsplit_once('.')
                .map(|(stem, _)| stem)
                .unwrap_or(filename)
                .replace(['_', '-'], " ")
        });

    let mut parsed = ParsedProcess {
        detected_format: detected.kind.code().to_string(),
        format_name: detected.name.clone(),
        source_name: filename.to_string(),
        title,
        raw_excerpt: content.chars().take(4000).collect(),
        ..Default::default()
    };

    visit_value(&value, None, &mut parsed);
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyser::types::{DetectedFormat, InputFormat};

    #[test]
    fn classify_type_covers_all_categories() {
        for t in ["userTask", "activity", "manual step"] {
            assert_eq!(classify_type(t), Some("task"), "{t}");
        }
        assert_eq!(classify_type("exclusiveGateway"), Some("gateway"));
        assert_eq!(classify_type("decision point"), Some("gateway"));
        assert_eq!(classify_type("startEvent"), Some("event"));
        assert_eq!(classify_type("dataObject"), None);
    }

    #[test]
    fn scope_kind_covers_all_categories() {
        for s in ["participants", "actor", "role"] {
            assert_eq!(scope_kind(s), "participant", "{s}");
        }
        assert_eq!(scope_kind("lanes"), "lane");
        assert_eq!(scope_kind("pool"), "lane");
        assert_eq!(scope_kind("dataObjects"), "data");
        assert_eq!(scope_kind("steps"), "task");
        assert_eq!(scope_kind("misc"), "other");
    }

    #[test]
    fn parse_derives_title_from_filename_when_absent() {
        // No title/name field → title derived from filename stem with separators
        // turned to spaces.
        let parsed = parse(
            "/path/to/order_intake-flow.json",
            "{}",
            &DetectedFormat { kind: InputFormat::JsonWorkflow, name: "JSON".into() },
        )
        .unwrap();
        assert_eq!(parsed.title, "order intake flow");
    }

    #[test]
    fn parse_classifies_gateways_events_and_data_via_kind_field() {
        // Uses the `kind` alias (not `type`), a gateway, an event, and a data scope.
        let json = r#"{
          "name": "Fallback Title",
          "nodes": [
            {"name":"Choose","kind":"exclusiveGateway"},
            {"name":"Done","kind":"endEvent"}
          ],
          "dataObjects": [{"name":"Invoice"}]
        }"#;
        let parsed = parse(
            "x.json",
            json,
            &DetectedFormat { kind: InputFormat::JsonWorkflow, name: "JSON".into() },
        )
        .unwrap();
        // `name` is used as title when `title` absent.
        assert_eq!(parsed.title, "Fallback Title");
        assert!(parsed.gateways.iter().any(|g| g.name == "Choose"));
        assert!(parsed.events.iter().any(|e| e.name == "Done"));
        assert!(parsed.data_objects.contains(&"Invoice".to_string()));
    }

    #[test]
    fn parses_basic_json_workflow() {
        let json = r#"{
          "title": "Order Workflow",
          "participants": [{"name":"Customer"}],
          "lanes": [{"name":"Kitchen"}],
          "tasks": [{"name":"Take Order","type":"userTask"}],
          "events": [{"name":"Start","type":"startEvent"}],
          "sequenceFlows": [{"sourceRef":"Start","targetRef":"Take Order"}]
        }"#;

        let parsed = parse(
            "order.json",
            json,
            &DetectedFormat {
                kind: InputFormat::JsonWorkflow,
                name: "JSON Workflow".to_string(),
            },
        )
        .unwrap();

        assert_eq!(parsed.title, "Order Workflow");
        assert_eq!(parsed.participants, vec!["Customer".to_string()]);
        assert_eq!(parsed.pools_and_lanes, vec!["Kitchen".to_string()]);
        assert_eq!(parsed.tasks[0].name, "Take Order");
        assert!(parsed.flows[0].contains("Start → Take Order"));
    }
}
