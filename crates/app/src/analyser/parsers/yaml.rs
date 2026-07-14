use anyhow::Result;

use crate::analyser::types::{DetectedFormat, ParsedProcess};
use simulator_domain::model::ProcessElement;

fn push_unique<T: PartialEq>(items: &mut Vec<T>, value: T) {
    if !items.contains(&value) {
        items.push(value);
    }
}

fn value_after_colon(line: &str) -> Option<String> {
    let (_, value) = line.split_once(':')?;
    let trimmed = value.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn parse(filename: &str, content: &str, detected: &DetectedFormat) -> Result<ParsedProcess> {
    let fallback_title = fallback_title(filename);
    let mut parsed = ParsedProcess {
        detected_format: detected.kind.code().to_string(),
        format_name: detected.name.clone(),
        source_name: filename.to_string(),
        title: fallback_title.clone(),
        raw_excerpt: content.chars().take(4000).collect(),
        ..Default::default()
    };

    let mut current_section = String::new();
    let mut pending_flow_source: Option<String> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if should_skip_line(trimmed) {
            continue;
        }

        if let Some(section) = parse_section_header(trimmed) {
            current_section = section;
            continue;
        }

        update_title_if_needed(&mut parsed, trimmed, &fallback_title);
        update_flow_if_needed(trimmed, &mut pending_flow_source, &mut parsed);
        if let Some(value) = extract_yaml_value(trimmed) {
            push_context_value(current_context(&current_section, trimmed), value, &mut parsed);
        }
    }

    Ok(parsed)
}

fn fallback_title(filename: &str) -> String {
    filename
        .rsplit_once('/')
        .map(|(_, base)| base)
        .unwrap_or(filename)
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(filename)
        .replace(['_', '-'], " ")
}

fn should_skip_line(trimmed: &str) -> bool {
    trimmed.is_empty() || trimmed.starts_with('#')
}

fn parse_section_header(trimmed: &str) -> Option<String> {
    (trimmed.ends_with(':') && !trimmed.starts_with('-'))
        .then(|| trimmed.trim_end_matches(':').to_ascii_lowercase())
}

fn update_title_if_needed(parsed: &mut ParsedProcess, trimmed: &str, fallback_title: &str) {
    let lower = trimmed.to_ascii_lowercase();
    if parsed.title != fallback_title {
        return;
    }
    if !(lower.starts_with("title:") || lower.starts_with("name:")) {
        return;
    }
    if let Some(value) = value_after_colon(trimmed) {
        parsed.title = value;
    }
}

fn update_flow_if_needed(
    trimmed: &str,
    pending_flow_source: &mut Option<String>,
    parsed: &mut ParsedProcess,
) {
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("source:") {
        *pending_flow_source = value_after_colon(trimmed);
        return;
    }
    if !lower.contains("target:") {
        return;
    }
    if let (Some(source), Some(target)) = (pending_flow_source.take(), value_after_colon(trimmed)) {
        push_unique(&mut parsed.flows, format!("{source} → {target}"));
    }
}

fn current_context<'a>(current_section: &'a str, trimmed: &'a str) -> &'a str {
    if current_section.is_empty() {
        trimmed
    } else {
        current_section
    }
}

fn extract_yaml_value(trimmed: &str) -> Option<String> {
    let captured = if trimmed.starts_with("- ") || trimmed.contains(':') {
        value_after_colon(trimmed)
            .or_else(|| Some(trimmed.trim_start_matches("- ").trim().to_string()))
    } else {
        Some(trimmed.to_string())
    };
    captured.filter(|value| !value.is_empty())
}

fn push_context_value(context: &str, value: String, parsed: &mut ParsedProcess) {
    let lower = context.to_ascii_lowercase();
    if lower.contains("participant") || lower.contains("actor") || lower.contains("role") {
        push_unique(&mut parsed.participants, value);
        return;
    }
    if lower.contains("lane") || lower.contains("pool") {
        push_unique(&mut parsed.pools_and_lanes, value);
        return;
    }
    if lower.contains("task") || lower.contains("activity") || lower.contains("step") {
        push_unique(
            &mut parsed.tasks,
            ProcessElement {
                name: value,
                element_type: "task".to_string(),
            },
        );
        return;
    }
    if lower.contains("event") {
        push_unique(
            &mut parsed.events,
            ProcessElement {
                name: value,
                element_type: "event".to_string(),
            },
        );
        return;
    }
    if lower.contains("gateway") || lower.contains("decision") {
        push_unique(
            &mut parsed.gateways,
            ProcessElement {
                name: value,
                element_type: "gateway".to_string(),
            },
        );
        return;
    }
    if lower.contains("data") {
        push_unique(&mut parsed.data_objects, value);
    }
}

#[cfg(test)]
mod tests {
    use super::parse;
    use crate::analyser::types::{DetectedFormat, InputFormat};

    #[test]
    fn parses_basic_yaml_workflow() {
        let yaml = r#"
title: Order Workflow
participants:
  - name: Customer
lanes:
  - name: Kitchen
tasks:
  - name: Take Order
flows:
  - source: Start
  - target: Take Order
"#;

        let parsed = parse(
            "order.yaml",
            yaml,
            &DetectedFormat {
                kind: InputFormat::YamlWorkflow,
                name: "YAML Workflow".to_string(),
            },
        )
        .unwrap();

        assert_eq!(parsed.title, "Order Workflow");
        assert!(parsed.participants.contains(&"Customer".to_string()));
        assert!(parsed.pools_and_lanes.contains(&"Kitchen".to_string()));
        assert!(parsed.tasks.iter().any(|task| task.name == "Take Order"));
    }

    #[test]
    fn parses_events_gateways_data_and_flows_with_comments() {
        // Hits the event/gateway/data branches of push_context_value, the
        // source→target flow path, a comment line (skipped), and the
        // fallback-title path (no title/name line).
        let yaml = r#"
# this is a comment, must be skipped
events:
  - name: Start
gateways:
  - name: In Stock?
dataObjects:
  - name: Invoice
flows:
  - source: Start
  - target: In Stock?
"#;
        let parsed = parse(
            "order_intake.yaml",
            yaml,
            &DetectedFormat {
                kind: InputFormat::YamlWorkflow,
                name: "YAML Workflow".to_string(),
            },
        )
        .unwrap();

        // No title/name line → fallback title from filename stem.
        assert_eq!(parsed.title, "order intake");
        assert!(parsed.events.iter().any(|e| e.name == "Start"));
        assert!(parsed.gateways.iter().any(|g| g.name == "In Stock?"));
        assert!(parsed.data_objects.iter().any(|d| d == "Invoice"));
        assert!(parsed.flows.iter().any(|f| f.contains("Start → In Stock?")));
    }
}
