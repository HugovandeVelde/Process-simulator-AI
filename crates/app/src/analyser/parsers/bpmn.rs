use std::collections::BTreeMap;

use anyhow::Result;

use crate::analyser::types::{DetectedFormat, ParsedProcess};
use simulator_domain::model::ProcessElement;

#[derive(Debug)]
struct XmlTag {
    name: String,
    attrs: BTreeMap<String, String>,
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn parse_attributes(raw: &str) -> BTreeMap<String, String> {
    let mut attrs = BTreeMap::new();
    let mut chars = raw.chars().peekable();

    skip_whitespace(&mut chars);
    while !tag_is_finished(&mut chars) {
        match read_attribute(&mut chars) {
            Some((key, value)) => {
                attrs.insert(key, value);
            }
            None => {
                if chars.next().is_none() {
                    break;
                }
            }
        }
    }

    attrs
}

fn skip_whitespace(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while matches!(chars.peek(), Some(ch) if ch.is_whitespace()) {
        chars.next();
    }
}

fn tag_is_finished(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    skip_whitespace(chars);
    matches!(chars.peek(), None | Some('/'))
}

fn read_attribute(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<(String, String)> {
    let key = read_attribute_key(chars)?;
    skip_whitespace(chars);
    if chars.peek() != Some(&'=') {
        return Some((key, String::new()));
    }
    chars.next();
    skip_whitespace(chars);
    read_attribute_value(chars).map(|value| (key, value))
}

fn read_attribute_key(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    skip_whitespace(chars);
    let mut key = String::new();
    while let Some(ch) = chars.peek() {
        if ch.is_whitespace() || *ch == '=' || *ch == '/' {
            break;
        }
        key.push(*ch);
        chars.next();
    }
    (!key.is_empty()).then_some(key)
}

fn read_attribute_value(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    let quote = chars.next()?;
    Some(if quote == '"' || quote == '\'' {
        read_quoted_value(chars, quote)
    } else {
        read_unquoted_value(chars, quote)
    })
}

fn read_quoted_value(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, quote: char) -> String {
    let mut value = String::new();
    for ch in chars.by_ref() {
        if ch == quote {
            break;
        }
        value.push(ch);
    }
    value
}

fn read_unquoted_value(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    first: char,
) -> String {
    let mut value = String::from(first);
    while let Some(ch) = chars.peek() {
        if ch.is_whitespace() || *ch == '/' {
            break;
        }
        value.push(*ch);
        chars.next();
    }
    value
}

fn scan_tags(xml: &str) -> Vec<XmlTag> {
    let mut tags = Vec::new();
    let mut cursor = 0usize;

    while let Some(start_rel) = xml[cursor..].find('<') {
        let start = cursor + start_rel;
        let Some(end_rel) = xml[start..].find('>') else {
            break;
        };
        let end = start + end_rel;
        let raw = xml[start + 1..end].trim();
        cursor = end + 1;

        if raw.is_empty()
            || raw.starts_with('/')
            || raw.starts_with('!')
            || raw.starts_with('?')
        {
            continue;
        }

        let tag_end = raw
            .find(|ch: char| ch.is_whitespace() || ch == '/')
            .unwrap_or(raw.len());
        let tag_name = raw[..tag_end].trim().to_string();
        let attrs = parse_attributes(raw[tag_end..].trim());
        tags.push(XmlTag {
            name: tag_name,
            attrs,
        });
    }

    tags
}

fn sanitize_name(value: Option<&String>, fallback: &str) -> String {
    let text = value.map(String::as_str).unwrap_or(fallback).trim();
    if text.is_empty() {
        fallback.to_string()
    } else {
        text.to_string()
    }
}

fn push_unique<T: PartialEq>(items: &mut Vec<T>, value: T) {
    if !items.contains(&value) {
        items.push(value);
    }
}

fn display_kind(local: &str) -> Option<&'static str> {
    match local {
        "participant" => Some("participant"),
        "task" => Some("task"),
        "userTask" => Some("user task"),
        "serviceTask" => Some("service task"),
        "manualTask" => Some("manual task"),
        "scriptTask" => Some("script task"),
        "businessRuleTask" => Some("business rule task"),
        "sendTask" => Some("send task"),
        "receiveTask" => Some("receive task"),
        "startEvent" => Some("start event"),
        "endEvent" => Some("end event"),
        "intermediateCatchEvent" => Some("intermediate catch event"),
        "intermediateThrowEvent" => Some("intermediate throw event"),
        "boundaryEvent" => Some("boundary event"),
        "event" => Some("event"),
        "exclusiveGateway" => Some("exclusive gateway"),
        "parallelGateway" => Some("parallel gateway"),
        "inclusiveGateway" => Some("inclusive gateway"),
        "eventBasedGateway" => Some("event-based gateway"),
        "complexGateway" => Some("complex gateway"),
        _ => None,
    }
}

fn is_gateway_kind(local: &str) -> bool {
    matches!(
        local,
        "exclusiveGateway"
            | "parallelGateway"
            | "inclusiveGateway"
            | "eventBasedGateway"
            | "complexGateway"
    )
}

fn build_node_labels(tags: &[XmlTag]) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    for tag in tags {
        let local = local_name(&tag.name);
        let Some(kind) = display_kind(local) else {
            continue;
        };
        let id = sanitize_name(tag.attrs.get("id"), "");
        if id.is_empty() {
            continue;
        }
        let name = sanitize_name(tag.attrs.get("name"), "");
        let label = if name.is_empty() {
            format!("{kind} ({id})")
        } else {
            format!("{name} ({kind})")
        };
        labels.insert(id, label);
    }
    labels
}

fn flow_endpoint_label(labels: &BTreeMap<String, String>, id: &str) -> String {
    labels.get(id).cloned().unwrap_or_else(|| id.to_string())
}

fn build_gateway_ids(tags: &[XmlTag]) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    for tag in tags {
        if is_gateway_kind(local_name(&tag.name)) {
            let id = sanitize_name(tag.attrs.get("id"), "");
            if !id.is_empty() {
                ids.insert(id);
            }
        }
    }
    ids
}

fn sequence_flow_label(
    source: &str,
    target: &str,
    name: &str,
    source_is_gateway: bool,
) -> String {
    if name == "Unnamed" {
        format!("{source} → {target}")
    } else if source_is_gateway {
        format!("{source} [{name}] → {target}")
    } else {
        format!("{source} → {target} [{name}]")
    }
}

fn infer_title(filename: &str, tags: &[XmlTag]) -> String {
    for tag in tags {
        let local = local_name(&tag.name);
        if (local == "process" || local == "definitions")
            && tag.attrs.get("name").is_some_and(|name| !name.trim().is_empty())
        {
            return tag.attrs.get("name").cloned().unwrap_or_default();
        }
    }
    filename
        .rsplit_once('/')
        .map(|(_, base)| base)
        .unwrap_or(filename)
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(filename)
        .replace(['_', '-'], " ")
}

pub fn parse(filename: &str, content: &str, detected: &DetectedFormat) -> Result<ParsedProcess> {
    let tags = scan_tags(content);
    let node_labels = build_node_labels(&tags);
    let gateway_ids = build_gateway_ids(&tags);
    let mut parsed = ParsedProcess {
        detected_format: detected.kind.code().to_string(),
        format_name: detected.name.clone(),
        source_name: filename.to_string(),
        title: infer_title(filename, &tags),
        raw_excerpt: content.chars().take(4000).collect(),
        ..Default::default()
    };

    for tag in tags {
        let local = local_name(&tag.name);
        let name = sanitize_name(tag.attrs.get("name"), "Unnamed");
        let id = sanitize_name(tag.attrs.get("id"), "no-id");

        match local {
            "participant" => push_unique(&mut parsed.participants, name),
            "lane" => push_unique(&mut parsed.pools_and_lanes, name),
            "task" | "userTask" | "serviceTask" | "manualTask" | "scriptTask"
            | "businessRuleTask" | "sendTask" | "receiveTask" => {
                push_unique(
                    &mut parsed.tasks,
                    ProcessElement {
                        name,
                        element_type: local.to_string(),
                    },
                );
            }
            "startEvent" | "endEvent" | "intermediateCatchEvent" | "intermediateThrowEvent"
            | "boundaryEvent" | "event" => {
                push_unique(
                    &mut parsed.events,
                    ProcessElement {
                        name,
                        element_type: local.to_string(),
                    },
                );
            }
            "exclusiveGateway" | "parallelGateway" | "inclusiveGateway"
            | "eventBasedGateway" | "complexGateway" => {
                push_unique(
                    &mut parsed.gateways,
                    ProcessElement {
                        name,
                        element_type: local.to_string(),
                    },
                );
            }
            "sequenceFlow" => {
                let source_ref = sanitize_name(tag.attrs.get("sourceRef"), "?");
                let target_ref = sanitize_name(tag.attrs.get("targetRef"), "?");
                let source = flow_endpoint_label(&node_labels, &source_ref);
                let target = flow_endpoint_label(&node_labels, &target_ref);
                let label =
                    sequence_flow_label(&source, &target, &name, gateway_ids.contains(&source_ref));
                push_unique(&mut parsed.flows, label);
            }
            "messageFlow" => {
                let source_ref = sanitize_name(tag.attrs.get("sourceRef"), "?");
                let target_ref = sanitize_name(tag.attrs.get("targetRef"), "?");
                let source = flow_endpoint_label(&node_labels, &source_ref);
                let target = flow_endpoint_label(&node_labels, &target_ref);
                let label = if name == "Unnamed" {
                    format!("{source} → {target}")
                } else {
                    format!("{source} → {target} [{name}]")
                };
                push_unique(&mut parsed.message_flows, label);
            }
            "dataObject" | "dataObjectReference" | "dataStore" | "dataStoreReference" => {
                push_unique(&mut parsed.data_objects, name);
            }
            _ => {
                let _ = id;
            }
        }
    }

    if parsed.participants.is_empty() && parsed.title != "Unnamed" {
        push_unique(&mut parsed.participants, parsed.title.clone());
    }

    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyser::types::{DetectedFormat, InputFormat};

    #[test]
    fn display_kind_maps_all_known_element_types() {
        let cases = [
            ("participant", "participant"),
            ("task", "task"),
            ("userTask", "user task"),
            ("serviceTask", "service task"),
            ("manualTask", "manual task"),
            ("scriptTask", "script task"),
            ("businessRuleTask", "business rule task"),
            ("sendTask", "send task"),
            ("receiveTask", "receive task"),
            ("startEvent", "start event"),
            ("endEvent", "end event"),
            ("intermediateCatchEvent", "intermediate catch event"),
            ("intermediateThrowEvent", "intermediate throw event"),
            ("boundaryEvent", "boundary event"),
            ("event", "event"),
            ("exclusiveGateway", "exclusive gateway"),
            ("parallelGateway", "parallel gateway"),
            ("inclusiveGateway", "inclusive gateway"),
            ("eventBasedGateway", "event-based gateway"),
            ("complexGateway", "complex gateway"),
        ];
        for (local, expected) in cases {
            assert_eq!(display_kind(local), Some(expected), "{local}");
        }
        assert_eq!(display_kind("sequenceFlow"), None);
        assert_eq!(display_kind("laneSet"), None);
    }

    #[test]
    fn is_gateway_kind_recognises_all_gateways() {
        for g in [
            "exclusiveGateway",
            "parallelGateway",
            "inclusiveGateway",
            "eventBasedGateway",
            "complexGateway",
        ] {
            assert!(is_gateway_kind(g), "{g}");
        }
        assert!(!is_gateway_kind("userTask"));
    }

    #[test]
    fn sequence_flow_label_covers_three_shapes() {
        // Unnamed → plain arrow.
        assert_eq!(sequence_flow_label("A", "B", "Unnamed", false), "A → B");
        // Named + source is gateway → label sits on the gateway side.
        assert_eq!(
            sequence_flow_label("G", "B", "Yes", true),
            "G [Yes] → B"
        );
        // Named + source not a gateway → label sits after the arrow.
        assert_eq!(
            sequence_flow_label("A", "B", "Finish", false),
            "A → B [Finish]"
        );
    }

    #[test]
    fn sanitize_name_uses_fallback_when_empty_or_blank() {
        assert_eq!(sanitize_name(Some(&"  ".to_string()), "fb"), "fb");
        assert_eq!(sanitize_name(None, "fb"), "fb");
        assert_eq!(sanitize_name(Some(&"Real".to_string()), "fb"), "Real");
    }

    #[test]
    fn build_node_labels_uses_id_when_name_absent() {
        let tags = vec![
            XmlTag {
                name: "bpmn:userTask".into(),
                attrs: [("id".to_string(), "T1".to_string())].into_iter().collect(),
            },
        ];
        let labels = build_node_labels(&tags);
        // No name → "<kind> (<id>)" form.
        assert_eq!(labels.get("T1").map(String::as_str), Some("user task (T1)"));
    }

    #[test]
    fn flow_endpoint_label_falls_back_to_raw_id() {
        let labels: BTreeMap<String, String> = BTreeMap::new();
        assert_eq!(flow_endpoint_label(&labels, "Unknown_1"), "Unknown_1");
    }

    #[test]
    fn parse_attributes_handles_single_quotes_and_unquoted() {
        // Single-quoted and unquoted attribute values both parse.
        let attrs = parse_attributes("id='X1' name=Bare");
        assert_eq!(attrs.get("id").map(String::as_str), Some("X1"));
        assert_eq!(attrs.get("name").map(String::as_str), Some("Bare"));
    }

    #[test]
    fn infer_title_falls_back_to_filename_when_no_process_name() {
        // No <process>/<definitions> name attr → derive from filename stem.
        let xml = r#"<definitions><process id="p1"><task id="t1" name="Do"/></process></definitions>"#;
        let parsed = parse(
            "/tmp/sales_order-v2.bpmn",
            xml,
            &DetectedFormat { kind: InputFormat::BpmnXml, name: "BPMN".into() },
        )
        .unwrap();
        assert_eq!(parsed.title, "sales order v2");
    }

    #[test]
    fn parses_basic_bpmn_elements() {
        let xml = r#"
        <bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
          <bpmn:process id="Process_1" name="Order Process">
            <bpmn:startEvent id="StartEvent_1" name="Start" />
            <bpmn:userTask id="Task_1" name="Take Order" />
            <bpmn:exclusiveGateway id="Gateway_1" name="In Stock?" />
            <bpmn:parallelGateway id="Gateway_2" />
            <bpmn:endEvent id="EndEvent_1" name="Done" />
            <bpmn:sequenceFlow id="Flow_1" sourceRef="StartEvent_1" targetRef="Task_1" />
            <bpmn:sequenceFlow id="Flow_2" name="Yes" sourceRef="Gateway_1" targetRef="Gateway_2" />
            <bpmn:sequenceFlow id="Flow_3" sourceRef="Gateway_2" targetRef="EndEvent_1" />
            <bpmn:sequenceFlow id="Flow_4" name="Finish" sourceRef="Task_1" targetRef="EndEvent_1" />
          </bpmn:process>
          <bpmn:collaboration id="Collaboration_1">
            <bpmn:participant id="Participant_1" name="Customer" processRef="Process_1" />
            <bpmn:messageFlow id="Flow_Message" sourceRef="Task_1" targetRef="Participant_1" />
          </bpmn:collaboration>
        </bpmn:definitions>
        "#;

        let parsed = parse(
            "order.bpmn",
            xml,
            &DetectedFormat {
                kind: InputFormat::BpmnXml,
                name: "BPMN 2.0 XML".to_string(),
            },
        )
        .unwrap();

        assert_eq!(parsed.title, "Order Process");
        assert_eq!(parsed.participants, vec!["Customer".to_string()]);
        assert_eq!(parsed.tasks[0].name, "Take Order");
        assert_eq!(parsed.events.len(), 2);
        assert_eq!(parsed.gateways[0].name, "In Stock?");
        assert_eq!(
            parsed.flows[0],
            "Start (start event) → Take Order (user task)"
        );
        assert_eq!(
            parsed.flows[1],
            "In Stock? (exclusive gateway) [Yes] → parallel gateway (Gateway_2)"
        );
        assert_eq!(
            parsed.flows[2],
            "parallel gateway (Gateway_2) → Done (end event)"
        );
        assert_eq!(
            parsed.flows[3],
            "Take Order (user task) → Done (end event) [Finish]"
        );
        assert_eq!(
            parsed.message_flows[0],
            "Take Order (user task) → Customer (participant)"
        );
    }
}
