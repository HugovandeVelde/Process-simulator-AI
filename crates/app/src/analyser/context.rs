use crate::analyser::types::ParsedProcess;
use simulator_domain::model::ProcessElement;

const ELEMENT_LIMIT: usize = 50;
const FLOW_LIMIT: usize = 100;

fn push_named_section(out: &mut String, title: &str, items: &[String]) {
    out.push_str(title);
    out.push('\n');
    if items.is_empty() {
        out.push_str("  (none)\n\n");
        return;
    }
    for item in items.iter().take(ELEMENT_LIMIT) {
        out.push_str("  - ");
        out.push_str(item);
        out.push('\n');
    }
    out.push('\n');
}

fn push_elements(out: &mut String, title: &str, items: &[ProcessElement]) {
    out.push_str(title);
    out.push('\n');
    if items.is_empty() {
        out.push_str("  (none)\n\n");
        return;
    }
    for item in items.iter().take(ELEMENT_LIMIT) {
        out.push_str("  - ");
        out.push_str(&item.name);
        if !item.element_type.is_empty() {
            out.push_str(" (");
            out.push_str(&item.element_type);
            out.push(')');
        }
        out.push('\n');
    }
    out.push('\n');
}

pub fn build_analysis_context(parsed: &ParsedProcess) -> String {
    let mut out = String::new();
    out.push_str("# Parsed Process Context\n\n");
    out.push_str("Format: ");
    out.push_str(&parsed.format_name);
    out.push('\n');
    out.push_str("Source: ");
    out.push_str(&parsed.source_name);
    out.push('\n');
    out.push_str("Title: ");
    out.push_str(&parsed.title);
    out.push_str("\n\n");

    push_named_section(&mut out, "Participants", &parsed.participants);
    push_named_section(&mut out, "Pools / Lanes", &parsed.pools_and_lanes);
    push_elements(&mut out, "Tasks", &parsed.tasks);
    push_elements(&mut out, "Events", &parsed.events);
    push_elements(&mut out, "Gateways", &parsed.gateways);

    let flows: Vec<String> = parsed.flows.iter().take(FLOW_LIMIT).cloned().collect();
    push_named_section(&mut out, "Sequence Flows", &flows);

    let message_flows: Vec<String> = parsed
        .message_flows
        .iter()
        .take(FLOW_LIMIT)
        .cloned()
        .collect();
    push_named_section(&mut out, "Message Flows", &message_flows);
    push_named_section(&mut out, "Data Objects", &parsed.data_objects);

    if !parsed.raw_excerpt.trim().is_empty() {
        out.push_str("Source excerpt:\n```text\n");
        out.push_str(parsed.raw_excerpt.trim());
        out.push_str("\n```\n");
    }

    out
}

pub fn default_overview(parsed: &ParsedProcess) -> String {
    let tasks = parsed.tasks.len();
    let participants = parsed.participants.len() + parsed.pools_and_lanes.len();
    format!(
        "Automatically generated analysis of {} from {}. The process currently exposes {} task(s) across {} actor or lane reference(s).",
        parsed.title, parsed.format_name, tasks, participants
    )
}

pub fn default_process_logic(parsed: &ParsedProcess) -> String {
    if !parsed.flows.is_empty() {
        return parsed
            .flows
            .iter()
            .take(12)
            .enumerate()
            .map(|(idx, flow)| format!("{}. {}", idx + 1, flow))
            .collect::<Vec<_>>()
            .join("\n");
    }

    if !parsed.tasks.is_empty() {
        return parsed
            .tasks
            .iter()
            .take(12)
            .enumerate()
            .map(|(idx, task)| format!("{}. {}", idx + 1, task.name))
            .collect::<Vec<_>>()
            .join("\n");
    }

    "1. No explicit task or flow logic could be extracted from the uploaded source.".to_string()
}

pub fn default_summary(parsed: &ParsedProcess) -> String {
    format!(
        "Generated from {} with {} task(s), {} event(s), {} gateway(s), and {} sequence flow(s).",
        parsed.format_name,
        parsed.tasks.len(),
        parsed.events.len(),
        parsed.gateways.len(),
        parsed.flows.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(name: &str, element_type: &str) -> ProcessElement {
        ProcessElement {
            name: name.to_string(),
            element_type: element_type.to_string(),
        }
    }

    // ── default_process_logic: three-way branch ──────────────────────────────

    #[test]
    fn default_process_logic_prefers_flows_when_present() {
        let parsed = ParsedProcess {
            flows: vec!["Start → Review".into(), "Review → Approve".into()],
            tasks: vec![task("Should be ignored", "task")],
            ..Default::default()
        };
        let logic = default_process_logic(&parsed);
        assert!(logic.starts_with("1. Start → Review"));
        assert!(logic.contains("2. Review → Approve"));
        assert!(!logic.contains("Should be ignored"));
    }

    #[test]
    fn default_process_logic_falls_back_to_tasks_when_no_flows() {
        let parsed = ParsedProcess {
            tasks: vec![task("Receive Order", "userTask"), task("Pack Items", "task")],
            ..Default::default()
        };
        let logic = default_process_logic(&parsed);
        assert!(logic.starts_with("1. Receive Order"));
        assert!(logic.contains("2. Pack Items"));
    }

    #[test]
    fn default_process_logic_uses_fallback_string_when_empty() {
        let parsed = ParsedProcess::default();
        let logic = default_process_logic(&parsed);
        assert!(logic.starts_with("1. No explicit task or flow logic"));
    }

    #[test]
    fn default_process_logic_caps_flows_at_twelve() {
        let parsed = ParsedProcess {
            flows: (1..=20).map(|i| format!("Flow {i}")).collect(),
            ..Default::default()
        };
        let logic = default_process_logic(&parsed);
        // Numbered list should stop at 12 — line 96 `.take(12)`.
        assert!(logic.contains("12. Flow 12"));
        assert!(!logic.contains("13. Flow 13"));
    }

    // ── default_overview / default_summary: simple format checks ─────────────

    #[test]
    fn default_overview_includes_title_format_and_counts() {
        let parsed = ParsedProcess {
            format_name: "BPMN 2.0 XML".into(),
            title: "Order Pizza".into(),
            tasks: vec![task("a", "task"), task("b", "task")],
            participants: vec!["Customer".into()],
            pools_and_lanes: vec!["Lane A".into(), "Lane B".into()],
            ..Default::default()
        };
        let overview = default_overview(&parsed);
        assert!(overview.contains("Order Pizza"));
        assert!(overview.contains("BPMN 2.0 XML"));
        // 2 tasks, 1 + 2 = 3 actor-or-lane references.
        assert!(overview.contains("2 task(s)"));
        assert!(overview.contains("3 actor or lane reference(s)"));
    }

    #[test]
    fn default_summary_reports_zero_counts_for_empty_process() {
        let parsed = ParsedProcess {
            format_name: "JSON Workflow".into(),
            ..Default::default()
        };
        let summary = default_summary(&parsed);
        assert!(summary.contains("JSON Workflow"));
        assert!(summary.contains("0 task(s)"));
        assert!(summary.contains("0 sequence flow(s)"));
    }

    // ── build_analysis_context: covers push_named_section + push_elements
    //    empty AND non-empty branches, plus the raw_excerpt trim-empty branch ──

    #[test]
    fn build_analysis_context_includes_none_marker_for_empty_collections() {
        let parsed = ParsedProcess {
            format_name: "YAML Workflow".into(),
            source_name: "demo.yaml".into(),
            title: "Demo".into(),
            ..Default::default()
        };
        let ctx = build_analysis_context(&parsed);
        // Header lines.
        assert!(ctx.contains("Format: YAML Workflow"));
        assert!(ctx.contains("Source: demo.yaml"));
        assert!(ctx.contains("Title: Demo"));
        // Each section emits "(none)" when its vec is empty.
        assert!(ctx.contains("Participants\n  (none)"));
        assert!(ctx.contains("Tasks\n  (none)"));
        assert!(ctx.contains("Sequence Flows\n  (none)"));
        assert!(ctx.contains("Data Objects\n  (none)"));
        // Whitespace-only raw_excerpt is treated as empty → no "Source excerpt:" block.
        assert!(!ctx.contains("Source excerpt:"));
    }

    #[test]
    fn build_analysis_context_renders_elements_with_and_without_type() {
        let parsed = ParsedProcess {
            participants: vec!["Customer".into(), "Cashier".into()],
            tasks: vec![
                task("Receive Order", "userTask"),
                task("Bare Task", ""), // empty element_type → no "(...)" suffix
            ],
            flows: vec!["A → B".into()],
            raw_excerpt: "  some original snippet  ".into(),
            ..Default::default()
        };
        let ctx = build_analysis_context(&parsed);
        // Non-empty named section iterates items.
        assert!(ctx.contains("  - Customer"));
        assert!(ctx.contains("  - Cashier"));
        // Element with type renders parenthesised type.
        assert!(ctx.contains("  - Receive Order (userTask)"));
        // Element with empty type does NOT render an empty "()" suffix (line 32 branch).
        assert!(ctx.contains("  - Bare Task\n"));
        assert!(!ctx.contains("Bare Task ()"));
        // Non-empty raw_excerpt is included AND trimmed.
        assert!(ctx.contains("Source excerpt:"));
        assert!(ctx.contains("some original snippet"));
        assert!(!ctx.contains("  some original snippet  ")); // verify trim happened
    }

    #[test]
    fn build_analysis_context_caps_flows_at_element_limit() {
        // build_analysis_context first trims flows to FLOW_LIMIT (100), but the
        // shared push_named_section helper applies its own ELEMENT_LIMIT (50)
        // when iterating — so the effective cap on emitted flow lines is 50.
        let parsed = ParsedProcess {
            flows: (1..=80).map(|i| format!("F{i}")).collect(),
            ..Default::default()
        };
        let ctx = build_analysis_context(&parsed);
        assert!(ctx.contains("- F1\n"));
        assert!(ctx.contains("- F50\n"));
        assert!(!ctx.contains("- F51\n"));
    }
}
