mod bpmn;
mod json;
mod yaml;

use anyhow::Result;

use crate::analyser::format_detect::detect_format;
use crate::analyser::types::{DetectedFormat, InputFormat, ParsedProcess};

pub fn parse_source(filename: &str, content: &str) -> Result<(DetectedFormat, ParsedProcess)> {
    let detected = detect_format(filename, content);
    let parsed = match detected.kind {
        InputFormat::BpmnXml => bpmn::parse(filename, content, &detected)?,
        InputFormat::JsonWorkflow => json::parse(filename, content, &detected)?,
        InputFormat::YamlWorkflow => yaml::parse(filename, content, &detected)?,
    };
    Ok((detected, parsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_source_dispatches_bpmn() {
        let xml = r#"
        <bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
          <bpmn:process id="Process_1" name="Order Process">
            <bpmn:userTask id="Task_1" name="Take Order" />
          </bpmn:process>
        </bpmn:definitions>
        "#;
        let (detected, parsed) = parse_source("order.bpmn", xml).unwrap();
        assert_eq!(detected.kind, InputFormat::BpmnXml);
        assert_eq!(parsed.title, "Order Process");
    }

    #[test]
    fn parse_source_dispatches_json() {
        let json = r#"{
          "title": "Order Workflow",
          "tasks": [{"name":"Take Order","type":"userTask"}]
        }"#;
        let (detected, parsed) = parse_source("order.json", json).unwrap();
        assert_eq!(detected.kind, InputFormat::JsonWorkflow);
        assert_eq!(parsed.title, "Order Workflow");
    }

    #[test]
    fn parse_source_dispatches_yaml() {
        let yaml = r#"
title: Order Workflow
tasks:
  - name: Take Order
"#;
        let (detected, parsed) = parse_source("order.yaml", yaml).unwrap();
        assert_eq!(detected.kind, InputFormat::YamlWorkflow);
        assert_eq!(parsed.title, "Order Workflow");
    }
}
