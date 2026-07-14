use simulator_domain::model::{ProcessElement, ProcessModel};
use anyhow::Result;
#[cfg(test)]
use anyhow::Context;
#[cfg(test)]
use std::fs;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    None,
    Overview,
    ParticipantsRoles,
    ParticipantsPools,
    ElementsTasks,
    ElementsEvents,
    ElementsGateways,
    SeqFlows,
    MsgFlows,
    DataObjects,
    ProcessLogic,
    Summary,
}

fn section_from_heading(heading: &str) -> Section {
    let lc = heading.to_lowercase();
    if lc.contains("overview") {
        Section::Overview
    } else if lc.contains("participant") || lc.contains("swimlane") {
        Section::ParticipantsRoles
    } else if lc.contains("process element") || lc.contains("elements") {
        Section::ElementsTasks
    } else if lc.contains("sequence flow") {
        Section::SeqFlows
    } else if lc.contains("message flow") {
        Section::MsgFlows
    } else if lc.contains("data") {
        Section::DataObjects
    } else if lc.contains("process logic") || lc.contains("logic") {
        Section::ProcessLogic
    } else if lc.contains("summary") {
        Section::Summary
    } else {
        Section::Overview
    }
}

fn refine_participant_section(section: &mut Section, sub: &str) {
    if !matches!(
        *section,
        Section::ParticipantsRoles | Section::ParticipantsPools
    ) {
        return;
    }
    let has_lane = sub.contains("lane") || sub.contains("functional unit");
    let has_pool =
        sub.contains("pool") || sub.contains("participant") || sub.contains("organizational unit");

    if has_lane || sub.contains("role") {
        *section = Section::ParticipantsPools;
    } else if has_pool {
        *section = Section::ParticipantsRoles;
    }
}

fn refine_element_section(section: &mut Section, sub: &str) {
    if !matches!(
        *section,
        Section::ElementsTasks | Section::ElementsEvents | Section::ElementsGateways
    ) {
        return;
    }
    if sub.contains("task") || sub.contains("activit") {
        *section = Section::ElementsTasks;
    } else if sub.contains("event") || sub.contains("milestone") {
        *section = Section::ElementsEvents;
    } else if sub.contains("gateway") {
        *section = Section::ElementsGateways;
    }
}

fn is_separator_or_blank(trimmed: &str) -> bool {
    trimmed.is_empty()
        || trimmed.chars().all(|c| c == '-' || c == ' ')
        || (trimmed.starts_with('|') && trimmed.chars().filter(|&c| c == '-').count() > 5)
}

fn append_blank_for_text_sections(model: &mut ProcessModel, section: Section) {
    match section {
        Section::ProcessLogic => model.process_logic.push('\n'),
        Section::Summary => model.summary.push('\n'),
        _ => {}
    }
}

fn parse_heading_line(model: &mut ProcessModel, trimmed: &str) -> Option<Section> {
    if trimmed.starts_with('#') && !trimmed.starts_with("### ") {
        let heading = trimmed.trim_start_matches('#').trim();
        if model.title.is_empty() {
            model.title = heading.to_string();
        }
        return Some(section_from_heading(heading));
    }
    None
}

fn parse_sub_heading_line(trimmed: &str, section: &mut Section) -> bool {
    if !trimmed.starts_with("### ") {
        return false;
    }
    let sub = trimmed.trim_start_matches("### ").trim().to_lowercase();
    refine_participant_section(section, &sub);
    refine_element_section(section, &sub);
    true
}

fn push_overview(model: &mut ProcessModel, trimmed: &str) {
    if !model.overview.is_empty() {
        model.overview.push(' ');
    }
    model.overview.push_str(trimmed);
}

fn push_actor(values: &mut Vec<String>, trimmed: &str) {
    if let Some(name) = extract_bullet(trimmed) {
        let normalized = normalize_actor_name(&name);
        if !normalized.is_empty() {
            values.push(normalized);
        }
    }
}

fn push_element(values: &mut Vec<ProcessElement>, trimmed: &str) {
    if let Some(raw_bullet) = extract_bullet(trimmed) {
        if let Some(el) = parse_element(&raw_bullet) {
            values.push(el);
        }
    }
}

fn parse_flow_line(trimmed: &str, is_message_flow: bool) -> Option<String> {
    if !trimmed.contains('→') && !trimmed.contains("->") {
        return None;
    }
    let flow = if is_message_flow {
        trimmed
            .trim_start_matches(char::is_numeric)
            .trim_start_matches(['.', ' ', '*', '-', '`'])
            .trim_end_matches('`')
            .trim()
            .to_string()
    } else {
        trimmed
            .trim_start_matches(['*', '-', '`'])
            .trim_end_matches(['`'])
            .trim()
            .to_string()
    };
    if flow.is_empty() {
        None
    } else {
        Some(flow)
    }
}

fn push_data_object(model: &mut ProcessModel, trimmed: &str) {
    if let Some(name) = extract_bullet(trimmed) {
        if !name.is_empty() && !name.starts_with('|') {
            model.data_objects.push(name);
        }
    }
}

fn dispatch_content_line(model: &mut ProcessModel, section: Section, trimmed: &str) {
    match section {
        Section::Overview => push_overview(model, trimmed),
        Section::ParticipantsRoles => push_actor(&mut model.participants, trimmed),
        Section::ParticipantsPools => push_actor(&mut model.pools_and_lanes, trimmed),
        Section::ElementsTasks => push_element(&mut model.tasks, trimmed),
        Section::ElementsEvents => push_element(&mut model.events, trimmed),
        Section::ElementsGateways => push_element(&mut model.gateways, trimmed),
        Section::SeqFlows => {
            if let Some(flow) = parse_flow_line(trimmed, false) {
                model.flows.push(flow);
            }
        }
        Section::MsgFlows => {
            if let Some(flow) = parse_flow_line(trimmed, true) {
                model.message_flows.push(flow);
            }
        }
        Section::DataObjects => push_data_object(model, trimmed),
        Section::ProcessLogic => {
            model.process_logic.push_str(trimmed);
            model.process_logic.push('\n');
        }
        Section::Summary => {
            model.summary.push_str(trimmed);
            model.summary.push('\n');
        }
        Section::None => {}
    }
}

/// Parse a Markdown report (as produced by the Analyser) into a `ProcessModel`.
///
/// The parser is section-driven: it walks the file line by line and switches
/// state whenever it encounters a `#` heading.  No regex is required; simple
/// prefix checks are sufficient for the structured reports the Analyser emits.
#[cfg(test)]
pub fn parse_md(path: &str) -> Result<ProcessModel> {
    let raw = fs::read_to_string(path).with_context(|| format!("Cannot read MD file: {path}"))?;
    parse_md_content(&raw)
}

/// Exposed separately for testing.
pub fn parse_md_content(raw: &str) -> Result<ProcessModel> {
    let mut model = ProcessModel::default();

    let mut section = Section::None;

    for line in raw.lines() {
        let trimmed = line.trim();

        if let Some(next_section) = parse_heading_line(&mut model, trimmed) {
            section = next_section;
            continue;
        }

        if parse_sub_heading_line(trimmed, &mut section) {
            continue;
        }

        if is_separator_or_blank(trimmed) {
            append_blank_for_text_sections(&mut model, section);
            continue;
        }

        dispatch_content_line(&mut model, section, trimmed);
    }

    dedupe_keep_order(&mut model.participants);
    dedupe_keep_order(&mut model.pools_and_lanes);

    Ok(model)
}

/// Try to read raw XML and attach it to the model (best-effort).
#[cfg(test)]
pub fn attach_xml(model: &mut ProcessModel, path: &str) -> Result<()> {
    let raw = fs::read_to_string(path).with_context(|| format!("Cannot read XML file: {path}"))?;
    model.raw_xml = Some(raw);
    Ok(())
}

// ── Helpers ──────────────────────────────────────────────────────────────────

/// Extract the text of a markdown bullet line (`* foo`, `- foo`, `• foo`).
fn extract_bullet(line: &str) -> Option<String> {
    let stripped = line.trim_start_matches(['*', '-', '•', '\t', ' ']).trim();
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

/// Parse an element bullet like `**Task: Bake the pizza** (Type: Task)`.
fn parse_element(raw: &str) -> Option<ProcessElement> {
    // Strip markdown bold markers
    let clean = raw.replace("**", "");

    // Try to split on " (Type:" or just ":"
    let (name_part, type_part) = if let Some(idx) = clean.find(" (Type:") {
        (
            &clean[..idx],
            clean[idx..]
                .trim_start_matches(" (Type:")
                .trim_end_matches(')')
                .trim(),
        )
    } else if let Some(idx) = clean.find(": ") {
        // "Task: Foo Bar" format
        (&clean[idx + 2..], &clean[..idx])
    } else {
        (clean.as_str(), "")
    };

    // Strip leading element-type prefix from name_part (e.g. "Task: Order a pizza" → "Order a pizza")
    let name = {
        let np = name_part.trim();
        if let Some(colon_pos) = np.find(": ") {
            let prefix = np[..colon_pos].to_lowercase();
            const KNOWN: &[&str] = &[
                "task",
                "event",
                "gateway",
                "servicetask",
                "usertask",
                "manualtask",
                "scripttask",
                "businessruletask",
                "sendtask",
                "receivetask",
                "startevent",
                "endevent",
                "intermediateevent",
                "intermediatecatchevent",
                "intermediatethrowevent",
                "exclusivegateway",
                "parallelgateway",
                "inclusivegateway",
                "eventbasedgateway",
                "complexgateway",
            ];
            if KNOWN.contains(&prefix.as_str()) {
                np[colon_pos + 2..].trim().to_string()
            } else {
                np.to_string()
            }
        } else {
            np.to_string()
        }
    };
    if name.is_empty() {
        return None;
    }

    Some(ProcessElement {
        name,
        element_type: type_part.trim().to_string(),
    })
}

fn normalize_actor_name(raw: &str) -> String {
    let mut value = raw.replace("**", "").trim().to_string();
    for prefix in ["pool:", "lane:", "role:"] {
        let lower = value.to_lowercase();
        if lower.starts_with(prefix) {
            value = value[prefix.len()..].trim().to_string();
        }
    }
    value
}

fn dedupe_keep_order(values: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    values.retain(|v| {
        let key = v.to_lowercase();
        seen.insert(key)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_path(extension: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        env::temp_dir().join(format!("sim_parser_{nanos}.{extension}"))
    }

    #[test]
    fn parses_pools_as_participants_and_lanes_as_resources() {
        let raw = r#"
# Order Process

## Participants
### Pools (Organizational Units)
*   **Customer**
*   **My Shop**

### Lanes (Functional Units)
*   **Sales Department** (Under My Shop)
*   **Delivery Department** (Under My Shop)
"#;

        let model = parse_md_content(raw).unwrap();
        assert_eq!(model.participants, vec!["Customer", "My Shop"]);
        assert_eq!(
            model.pools_and_lanes,
            vec![
                "Sales Department (Under My Shop)",
                "Delivery Department (Under My Shop)",
            ]
        );
    }

    #[test]
    fn parse_md_content_routes_sections_and_dedupes_actors() {
        let raw = r#"
# Order Process

## Overview
The customer places an order.

## Participants
### Pools
* Customer
* Customer

### Lanes
* Kitchen

## Process Elements
### Tasks
* **Task: Take Order** (Type: Task)
* **Bake Pizza** (Type: Task)

### Events
* **Start** (Type: StartEvent)

### Gateways
* **In Stock?** (Type: ExclusiveGateway)

## Sequence Flows
* Start -> Take Order

## Message Flows
1. Customer → Kitchen

## Data Objects
* Order ticket

## Process Logic
Line one.

Line two.

## Summary
Short summary.
"#;

        let model = parse_md_content(raw).unwrap();
        assert_eq!(model.title, "Order Process");
        assert_eq!(model.overview, "The customer places an order.");
        assert_eq!(model.participants, vec!["Customer"]);
        assert_eq!(model.pools_and_lanes, vec!["Kitchen"]);
        assert_eq!(model.tasks.len(), 2);
        assert_eq!(model.tasks[0].name, "Take Order");
        assert_eq!(model.events[0].name, "Start");
        assert_eq!(model.gateways[0].name, "In Stock?");
        assert_eq!(model.flows, vec!["Start -> Take Order"]);
        assert_eq!(model.message_flows, vec!["Customer → Kitchen"]);
        assert_eq!(model.data_objects, vec!["Order ticket"]);
        assert!(model.process_logic.contains("Line one."));
        assert!(model.process_logic.contains("Line two."));
        assert!(model.summary.contains("Short summary."));
    }

    #[test]
    fn parse_md_reads_file_and_attach_xml_reads_raw_content() {
        let md_path = unique_temp_path("md");
        let xml_path = unique_temp_path("xml");
        fs::write(&md_path, "# Sample\n\n## Process Logic\nHello\n").unwrap();
        fs::write(&xml_path, "<definitions>abc</definitions>").unwrap();

        let mut model = parse_md(md_path.to_str().unwrap()).unwrap();
        attach_xml(&mut model, xml_path.to_str().unwrap()).unwrap();

        assert_eq!(model.title, "Sample");
        assert_eq!(model.raw_xml.as_deref(), Some("<definitions>abc</definitions>"));

        let _ = fs::remove_file(md_path);
        let _ = fs::remove_file(xml_path);
    }

    #[test]
    fn attach_xml_returns_error_for_missing_file() {
        let mut model = ProcessModel::default();
        let missing = unique_temp_path("xml");
        let err = attach_xml(&mut model, missing.to_str().unwrap()).unwrap_err();
        assert!(err.to_string().contains("Cannot read XML file"));
    }
}
