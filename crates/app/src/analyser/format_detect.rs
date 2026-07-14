use crate::analyser::types::{DetectedFormat, InputFormat};

fn extension(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn looks_like_json(content: &str) -> bool {
    matches!(content.trim_start().chars().next(), Some('{') | Some('['))
}

fn looks_like_xml(content: &str) -> bool {
    content.trim_start().starts_with('<')
}

pub fn detect_format(filename: &str, content: &str) -> DetectedFormat {
    let ext = extension(filename);
    let lowered = content.trim_start().to_ascii_lowercase();

    let kind = match ext.as_str() {
        "json" => InputFormat::JsonWorkflow,
        "yaml" | "yml" => InputFormat::YamlWorkflow,
        "bpmn" | "xml" | "bpmn20.xml" => InputFormat::BpmnXml,
        _ if looks_like_json(content) => InputFormat::JsonWorkflow,
        _ if looks_like_xml(content)
            && (lowered.contains("definitions") || lowered.contains("bpmn")) =>
        {
            InputFormat::BpmnXml
        }
        _ => InputFormat::YamlWorkflow,
    };

    DetectedFormat {
        kind,
        name: kind.label().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::detect_format;

    #[test]
    fn detects_json_by_extension() {
        let detected = detect_format("order.json", "{\"tasks\":[]}");
        assert_eq!(detected.name, "JSON Workflow");
    }

    #[test]
    fn detects_bpmn_xml_by_content() {
        let detected = detect_format(
            "order.upload",
            r#"<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL"></bpmn:definitions>"#,
        );
        assert_eq!(detected.name, "BPMN 2.0 XML");
    }

    #[test]
    fn detects_yaml_by_yaml_extension() {
        let detected = detect_format("flow.yaml", "tasks: []");
        assert_eq!(detected.name, "YAML Workflow");
    }

    #[test]
    fn detects_yaml_by_yml_extension() {
        let detected = detect_format("flow.yml", "tasks: []");
        assert_eq!(detected.name, "YAML Workflow");
    }

    #[test]
    fn detects_bpmn_by_xml_extension() {
        let detected = detect_format("flow.xml", "<root/>");
        assert_eq!(detected.name, "BPMN 2.0 XML");
    }

    #[test]
    fn detects_json_by_content_shape_when_extension_unknown() {
        let detected = detect_format("upload.bin", "  [\"a\", \"b\"]");
        assert_eq!(detected.name, "JSON Workflow");
    }

    #[test]
    fn xml_shaped_content_without_bpmn_keywords_falls_through_to_yaml() {
        // Looks like XML (starts with '<') but mentions neither "bpmn" nor "definitions" —
        // the BPMN content branch should be skipped and the default YAML arm hit.
        let detected = detect_format("upload.bin", "<root><child/></root>");
        assert_eq!(detected.name, "YAML Workflow");
    }

    #[test]
    fn unknown_extension_with_plain_text_returns_yaml_default() {
        // Hits the `_ => InputFormat::YamlWorkflow` fallback (line 32) — no recognised
        // extension and content is neither JSON-shaped nor XML-shaped.
        let detected = detect_format("notes", "just some prose, nothing structured");
        assert_eq!(detected.name, "YAML Workflow");
    }

    #[test]
    fn empty_content_returns_yaml_default() {
        let detected = detect_format("blank", "");
        assert_eq!(detected.name, "YAML Workflow");
    }
}
