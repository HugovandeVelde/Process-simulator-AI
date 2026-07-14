/// A single named process element (task, event, or gateway).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessElement {
    pub name: String,
    pub element_type: String,
}

/// The full in-memory representation of a business process, extracted from a
/// Markdown report (and optionally from a raw XML source).
#[derive(Debug, Clone, Default)]
pub struct ProcessModel {
    /// Human-readable title / first heading from the report.
    pub title: String,
    /// Overview paragraph.
    pub overview: String,
    /// Named roles / participants (e.g. "Pizza Customer").
    pub participants: Vec<String>,
    /// Pools and lane names (e.g. "delivery boy").
    pub pools_and_lanes: Vec<String>,
    /// All task elements.
    pub tasks: Vec<ProcessElement>,
    /// All event elements (start, end, intermediate).
    pub events: Vec<ProcessElement>,
    /// All gateway elements.
    pub gateways: Vec<ProcessElement>,
    /// Sequence-flow strings ("A → B").
    pub flows: Vec<String>,
    /// Message-flow strings.
    pub message_flows: Vec<String>,
    /// Data objects / message payloads.
    pub data_objects: Vec<String>,
    /// The numbered "Process Logic" section – verbatim text.
    pub process_logic: String,
    /// The "Summary" section – verbatim text.
    pub summary: String,
    /// Raw XML content when provided by the user (optional).
    pub raw_xml: Option<String>,
    /// Optional change description supplied by the user.
    pub changes: Option<String>,
    /// How many simulation runs to generate (1 = single narrative, >1 = batch table).
    pub n_runs: usize,
    /// Strongly-typed BPMN topology, populated from `raw_xml` when available.
    /// `None` for markdown-only models or when XML parsing failed.
    pub graph: Option<crate::topology::ProcessGraph>,
}

impl ProcessModel {
    fn push_string_list_section(out: &mut String, title: &str, items: &[String]) {
        if items.is_empty() {
            return;
        }
        out.push_str(title);
        out.push('\n');
        for item in items {
            out.push_str(&format!("  - {}\n", item));
        }
        out.push('\n');
    }

    fn push_element_list_section(out: &mut String, title: &str, items: &[ProcessElement]) {
        if items.is_empty() {
            return;
        }
        out.push_str(title);
        out.push('\n');
        for item in items {
            out.push_str(&format!("  - {} ({})\n", item.name, item.element_type));
        }
        out.push('\n');
    }

    /// A compact text dump used for LLM context (keeps prompts concise).
    pub fn to_context_string(&self) -> String {
        let mut out = String::new();

        out.push_str(&format!("# Process: {}\n\n", self.title));
        out.push_str(&format!("Overview: {}\n\n", self.overview));

        Self::push_string_list_section(
            &mut out,
            "Participants (pools / high-level):",
            &self.participants,
        );
        Self::push_string_list_section(
            &mut out,
            "Roles & Lanes (specific task performers — use these as resources):",
            &self.pools_and_lanes,
        );
        Self::push_element_list_section(&mut out, "Tasks:", &self.tasks);
        Self::push_element_list_section(&mut out, "Events:", &self.events);
        Self::push_element_list_section(&mut out, "Gateways:", &self.gateways);
        Self::push_string_list_section(&mut out, "Message Flows:", &self.message_flows);

        out.push_str("## Process Logic\n");
        out.push_str(&self.process_logic);
        out.push('\n');

        if !self.summary.is_empty() {
            out.push_str("\n## Summary\n");
            out.push_str(&self.summary);
            out.push('\n');
        }

        if let Some(xml) = &self.raw_xml {
            // Include only a prefix to avoid overwhelming the context window
            let snippet: String = xml.chars().take(3000).collect();
            out.push_str("\n## Raw XML (first 3000 chars)\n```xml\n");
            out.push_str(&snippet);
            out.push_str("\n```\n");
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_element(name: &str, t: &str) -> ProcessElement {
        ProcessElement { name: name.to_string(), element_type: t.to_string() }
    }

    #[test]
    fn context_string_includes_title_and_overview() {
        let model = ProcessModel {
            title: "Loan Approval".to_string(),
            overview: "Handles loan applications.".to_string(),
            ..Default::default()
        };
        let ctx = model.to_context_string();
        assert!(ctx.contains("# Process: Loan Approval\n"));
        assert!(ctx.contains("Overview: Handles loan applications.\n"));
    }

    #[test]
    fn context_string_skips_empty_sections() {
        let model = ProcessModel {
            title: "T".to_string(),
            ..Default::default()
        };
        let ctx = model.to_context_string();
        assert!(!ctx.contains("Participants"));
        assert!(!ctx.contains("Roles & Lanes"));
        assert!(!ctx.contains("Tasks:"));
        assert!(!ctx.contains("Events:"));
        assert!(!ctx.contains("## Summary"));
        assert!(!ctx.contains("Raw XML"));
    }

    #[test]
    fn context_string_includes_participants_and_lanes() {
        let model = ProcessModel {
            title: "T".to_string(),
            participants: vec!["Customer".to_string()],
            pools_and_lanes: vec!["Clerk".to_string()],
            ..Default::default()
        };
        let ctx = model.to_context_string();
        assert!(ctx.contains("Participants (pools / high-level):"));
        assert!(ctx.contains("  - Customer\n"));
        assert!(ctx.contains("Roles & Lanes (specific task performers"));
        assert!(ctx.contains("  - Clerk\n"));
    }

    #[test]
    fn context_string_includes_tasks_and_events() {
        let model = ProcessModel {
            title: "T".to_string(),
            tasks: vec![make_element("Order Pizza", "task")],
            events: vec![make_element("Start", "startEvent")],
            gateways: vec![make_element("In Stock?", "exclusiveGateway")],
            ..Default::default()
        };
        let ctx = model.to_context_string();
        assert!(ctx.contains("  - Order Pizza (task)\n"));
        assert!(ctx.contains("  - Start (startEvent)\n"));
        assert!(ctx.contains("  - In Stock? (exclusiveGateway)\n"));
    }

    #[test]
    fn context_string_includes_summary_when_non_empty() {
        let model = ProcessModel {
            title: "T".to_string(),
            summary: "This is the summary.".to_string(),
            ..Default::default()
        };
        let ctx = model.to_context_string();
        assert!(ctx.contains("## Summary\n"));
        assert!(ctx.contains("This is the summary."));
    }

    #[test]
    fn context_string_omits_summary_when_empty() {
        let model = ProcessModel { title: "T".to_string(), ..Default::default() };
        assert!(!model.to_context_string().contains("## Summary"));
    }

    #[test]
    fn context_string_includes_raw_xml_snippet() {
        let model = ProcessModel {
            title: "T".to_string(),
            raw_xml: Some("<definitions>content</definitions>".to_string()),
            ..Default::default()
        };
        let ctx = model.to_context_string();
        assert!(ctx.contains("## Raw XML (first 3000 chars)\n```xml\n"));
        assert!(ctx.contains("<definitions>content</definitions>"));
    }

    #[test]
    fn context_string_truncates_raw_xml_at_3000_chars() {
        let long_xml: String = "x".repeat(4000);
        let model = ProcessModel {
            title: "T".to_string(),
            raw_xml: Some(long_xml),
            ..Default::default()
        };
        let ctx = model.to_context_string();
        // The snippet should be exactly 3000 'x' chars
        let start = ctx.find("```xml\n").unwrap() + "```xml\n".len();
        let end = ctx.find("\n```\n").unwrap();
        assert_eq!(end - start, 3000);
    }

    #[test]
    fn context_string_includes_message_flows() {
        let model = ProcessModel {
            title: "T".to_string(),
            message_flows: vec!["A → B".to_string()],
            ..Default::default()
        };
        let ctx = model.to_context_string();
        assert!(ctx.contains("Message Flows:"));
        assert!(ctx.contains("  - A → B\n"));
    }

    #[test]
    fn process_model_carries_optional_graph() {
        use crate::topology::{ProcessGraph, GraphNode, NodeKind};
        let model = ProcessModel {
            title: "T".to_string(),
            graph: Some(ProcessGraph {
                nodes: vec![GraphNode {
                    id: "Task_1".to_string(),
                    name: "Hello".to_string(),
                    kind: NodeKind::Task,
                }],
                edges: vec![],
                start_node_ids: vec![],
                end_node_ids: vec![],
            }),
            ..Default::default()
        };
        assert!(model.graph.is_some());
        assert_eq!(model.graph.as_ref().unwrap().nodes.len(), 1);
    }

    #[test]
    fn process_model_default_has_no_graph() {
        let model = ProcessModel::default();
        assert!(model.graph.is_none());
    }
}
