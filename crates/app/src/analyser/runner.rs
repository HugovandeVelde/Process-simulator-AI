use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use serde_json::json;

use crate::analyser::context::{build_analysis_context, default_overview, default_process_logic, default_summary};
use crate::analyser::parsers::parse_source;
use crate::analyser::storage;
use crate::analyser::template::render_template;
use crate::analyser::types::{
    AgentOutputEvent, AgentStatusEvent, AnalysisOutcome, AnalyserAgentConfig, ParsedProcess,
    TemplateSections,
};
use crate::api_types::AnalyserRunRequest;
use simulator_domain::model::ProcessElement;
use simulator_domain::ports::llm::{ChatMessage, ChatOptions, LlmClient, TokenUsage, UsageSink};

type OutputSink = Arc<dyn Fn(AgentOutputEvent) + Send + Sync>;
type StatusSink = Arc<dyn Fn(AgentStatusEvent) + Send + Sync>;

fn agent_key(label: &str) -> String {
    // Map each char to lowercased-alphanumeric or '_', then collapse any run
    // of consecutive '_' to a single one via Vec::dedup_by. The previous
    // `.replace("__", "_")` was single-pass and left "___" → "__"; using
    // dedup_by handles arbitrary-length separator runs in one shot.
    let mut chars: Vec<char> = label
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    chars.dedup_by(|a, b| *a == '_' && *b == '_');
    chars.iter().collect::<String>().trim_matches('_').to_string()
}

fn emit_status(
    sink: &StatusSink,
    agent: &str,
    label: &str,
    phase: &str,
    status: &str,
    message: impl Into<String>,
) {
    sink(AgentStatusEvent {
        agent: agent.to_string(),
        label: label.to_string(),
        phase: phase.to_string(),
        status: status.to_string(),
        cycle: 1,
        message: message.into(),
    });
}

fn normalize_bullets(items: &[String]) -> String {
    items
        .iter()
        .map(|item| format!("* {}", item))
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize_elements(items: &[ProcessElement], default_type: &str) -> String {
    items
        .iter()
        .map(|item| {
            let element_type = if item.element_type.trim().is_empty() {
                default_type.to_string()
            } else {
                item.element_type.clone()
            };
            format!("* **{}** (Type: {})", item.name, element_type)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_code_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("```") {
        let without_open = trimmed
            .trim_start_matches("```markdown")
            .trim_start_matches("```md")
            .trim_start_matches("```");
        return without_open.trim().trim_end_matches("```").trim().to_string();
    }
    trimmed.to_string()
}

fn normalize_markdown_symbols(raw: &str) -> String {
    raw.replace(r"${\rightarrow}$", "→")
        .replace(r"$\rightarrow$", "→")
        .replace(r"\(\rightarrow\)", "→")
        .replace(r"\rightarrow", "→")
        .replace(r"\_", "_")
}

fn compress_text(raw: &str) -> String {
    raw.lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn build_messages(agent: &AnalyserAgentConfig, task: &str, context: &str) -> Vec<serde_json::Value> {
    vec![
        json!({
            "role": "system",
            "content": agent.instructions
        }),
        json!({
            "role": "user",
            "content": format!("Task:\n{task}\n\nContext:\n{context}")
        }),
    ]
}

async fn run_agent_stage(
    llm: &dyn LlmClient,
    agent: &AnalyserAgentConfig,
    phase: &str,
    task: &str,
    context: &str,
    output_sink: OutputSink,
    status_sink: StatusSink,
    usage_acc: Arc<Mutex<TokenUsage>>,
) -> Result<String> {
    let label = agent.name.trim();
    let agent_id = agent_key(label);
    emit_status(
        &status_sink,
        &agent_id,
        label,
        phase,
        "working",
        format!("{label} is analysing the uploaded process."),
    );

    let port_messages: Vec<ChatMessage> = build_messages(agent, task, context)
        .into_iter()
        .filter_map(|m| {
            let role = m["role"].as_str()?.to_string();
            let content = m["content"].as_str()?.to_string();
            Some(ChatMessage { role, content })
        })
        .collect();

    // Token-counting: accumulate this stage's token usage into the shared
    // analyser total. The sink fires once when the streaming response completes.
    let usage_acc_sink = Arc::clone(&usage_acc);
    let options = ChatOptions {
        temperature: 0.2,
        num_predict: 4096,
        emit_thinking: false,
        usage_sink: Some(UsageSink::new(move |u: TokenUsage| {
            let mut acc = usage_acc_sink.lock().expect("analyser usage mutex");
            acc.input_tokens += u.input_tokens;
            acc.output_tokens += u.output_tokens;
        })),
    };

    let output_sink = Arc::clone(&output_sink);
    let agent_id_callback = agent_id.clone();
    let label_callback = label.to_string();
    let phase_callback = phase.to_string();

    let mut stream = llm.chat_stream(port_messages, options).await?;
    let mut response = String::new();
    while let Some(chunk) = stream.next().await {
        let chunk: String = chunk?;
        // Always accumulate every byte the LLM emits — whitespace-only chunks
        // carry the newlines between markdown sections, and dropping them
        // glues headings to preceding text (e.g. `business## Overview`).
        response.push_str(&chunk);
        // The UI status feed skips pure-whitespace chunks because they're
        // not useful as progress signals.
        if !chunk.trim().is_empty() {
            output_sink(AgentOutputEvent {
                agent: agent_id_callback.clone(),
                label: label_callback.clone(),
                phase: phase_callback.clone(),
                cycle: 1,
                chunk: chunk.clone(),
            });
        }
    }

    emit_status(
        &status_sink,
        &agent_id,
        label,
        phase,
        "done",
        format!("{label} finished."),
    );

    Ok(compress_text(&strip_code_fences(&response)))
}

fn build_sections(
    parsed: &ParsedProcess,
    structure_notes: &str,
    flow_notes: &str,
    reporter_markdown: &str,
) -> TemplateSections {
    let overview = if structure_notes.trim().is_empty() {
        default_overview(parsed)
    } else {
        structure_notes.trim().to_string()
    };
    let process_logic = if flow_notes.trim().is_empty() {
        default_process_logic(parsed)
    } else {
        flow_notes.trim().to_string()
    };
    let summary = if reporter_markdown.trim().is_empty() {
        default_summary(parsed)
    } else {
        format!(
            "{}\n\nReporter notes were incorporated into the final markdown output.",
            default_summary(parsed)
        )
    };

    TemplateSections {
        title: parsed.title.clone(),
        overview,
        participants: normalize_bullets(&parsed.participants),
        pools_and_lanes: normalize_bullets(&parsed.pools_and_lanes),
        tasks: normalize_elements(&parsed.tasks, "Task"),
        events: normalize_elements(&parsed.events, "Event"),
        gateways: normalize_elements(&parsed.gateways, "Gateway"),
        flows: normalize_bullets(&parsed.flows),
        message_flows: normalize_bullets(&parsed.message_flows),
        data_objects: normalize_bullets(&parsed.data_objects),
        process_logic,
        summary,
    }
}

fn attach_xml_if_needed(
    parsed_source: &ParsedProcess,
    content: &str,
    model: &mut simulator_domain::model::ProcessModel,
) {
    if parsed_source.detected_format == "BPMN_XML" {
        model.raw_xml = Some(content.to_string());
        // Also extract strongly-typed graph topology. On parse failure, leave
        // graph = None and log a warning — the markdown report is the source
        // of truth and the simulation falls back to topo-sort scheduling.
        match simulator_domain::topology::extract_topology(content) {
            Ok(graph) => {
                model.graph = Some(graph);
            }
            Err(e) => {
                eprintln!("[topology] Failed to extract BPMN graph: {e}");
            }
        }
    }
}

fn build_fallback_markdown(
    parsed: &ParsedProcess,
    template: &str,
    structure_notes: &str,
    flow_notes: &str,
    reporter_markdown: &str,
) -> String {
    render_template(
        template,
        &build_sections(parsed, structure_notes, flow_notes, reporter_markdown),
    )
}

fn try_parse_candidate(parsed_source: &ParsedProcess, content: &str, candidate: &str) -> Result<simulator_domain::model::ProcessModel> {
    let mut model = crate::parser::parse_md_content(candidate)?;
    attach_xml_if_needed(parsed_source, content, &mut model);
    model.n_runs = 1;
    if model.title.trim().is_empty() {
        return Err(anyhow!("Generated markdown did not contain a title."));
    }
    Ok(model)
}

pub async fn run_analysis(
    llm: &dyn LlmClient,
    req: &AnalyserRunRequest,
    output_sink: OutputSink,
    status_sink: StatusSink,
) -> Result<AnalysisOutcome> {
    let bundle = storage::load_bundle()?;
    let parser_label = "Parser";
    let parser_agent = agent_key(parser_label);
    emit_status(
        &status_sink,
        &parser_agent,
        parser_label,
        "parser",
        "working",
        "Parsing uploaded diagram into normalized process facts.",
    );
    let (_detected, parsed) = parse_source(&req.filename, &req.content)?;
    let parser_summary = format!(
        "Detected {}.\nParticipants: {}\nLanes: {}\nTasks: {}\nEvents: {}\nGateways: {}\nFlows: {}",
        parsed.format_name,
        parsed.participants.len(),
        parsed.pools_and_lanes.len(),
        parsed.tasks.len(),
        parsed.events.len(),
        parsed.gateways.len(),
        parsed.flows.len()
    );
    output_sink(AgentOutputEvent {
        agent: parser_agent.clone(),
        label: parser_label.to_string(),
        phase: "parser".to_string(),
        cycle: 1,
        chunk: parser_summary,
    });
    emit_status(
        &status_sink,
        &parser_agent,
        parser_label,
        "parser",
        "done",
        "Parser finished extracting process facts.",
    );

    let context = build_analysis_context(&parsed);

    // Token-counting: shared accumulator summed across every LLM agent stage.
    let usage_acc = Arc::new(Mutex::new(TokenUsage::default()));

    let actor_task = "Extract the explicit participants, lanes, and actor-role assignments from the parsed process facts for a downstream report writer.";
    let structure_task = "Summarize the explicit structural BPMN/workflow inventory from the parsed process facts for a downstream report writer.";
    let flow_task = "Summarize the explicit execution order, branches, gateway behavior, and message/sequence flow facts for a downstream report writer.";
    let data_task = "Summarize the explicit data objects, message exchanges, and modeled data artifacts from the parsed process facts for a downstream report writer.";
    let reporter_task = format!(
        "Write the final markdown report for the Simulator. Follow this template exactly:\n\n{}",
        bundle.template_markdown
    );

    let actor_future = run_agent_stage(
        llm,
        &bundle.settings.actor_agent,
        "actors",
        actor_task,
        &context,
        Arc::clone(&output_sink),
        Arc::clone(&status_sink),
        Arc::clone(&usage_acc),
    );
    let structure_future = run_agent_stage(
        llm,
        &bundle.settings.structure_agent,
        "structure",
        structure_task,
        &context,
        Arc::clone(&output_sink),
        Arc::clone(&status_sink),
        Arc::clone(&usage_acc),
    );
    let flow_future = run_agent_stage(
        llm,
        &bundle.settings.flow_agent,
        "flow",
        flow_task,
        &context,
        Arc::clone(&output_sink),
        Arc::clone(&status_sink),
        Arc::clone(&usage_acc),
    );
    let data_future = run_agent_stage(
        llm,
        &bundle.settings.data_agent,
        "data",
        data_task,
        &context,
        Arc::clone(&output_sink),
        Arc::clone(&status_sink),
        Arc::clone(&usage_acc),
    );

    let (actor_notes, structure_notes, flow_notes, data_notes) = if bundle.settings.parallel_execution {
        tokio::try_join!(actor_future, structure_future, flow_future, data_future)?
    } else {
        let actor_notes = actor_future.await?;
        let structure_notes = structure_future.await?;
        let flow_notes = flow_future.await?;
        let data_notes = data_future.await?;
        (actor_notes, structure_notes, flow_notes, data_notes)
    };

    let reporter_context = format!(
        "{context}\n\nActor notes:\n{actor_notes}\n\nStructure notes:\n{structure_notes}\n\nFlow notes:\n{flow_notes}\n\nData notes:\n{data_notes}"
    );
    let reporter_markdown = run_agent_stage(
        llm,
        &bundle.settings.reporter_agent,
        "reporter",
        &reporter_task,
        &reporter_context,
        Arc::clone(&output_sink),
        Arc::clone(&status_sink),
        Arc::clone(&usage_acc),
    )
    .await?;

    let primary_markdown = normalize_markdown_symbols(&strip_code_fences(&reporter_markdown));
    let fallback_markdown = build_fallback_markdown(
        &parsed,
        &bundle.template_markdown,
        &structure_notes,
        &flow_notes,
        &primary_markdown,
    );

    let (markdown, model) = match try_parse_candidate(&parsed, &req.content, &primary_markdown) {
        Ok(model) => (primary_markdown, model),
        Err(_) => {
            let model = try_parse_candidate(&parsed, &req.content, &fallback_markdown)?;
            (fallback_markdown, model)
        }
    };

    let token_usage = *usage_acc.lock().expect("analyser usage mutex");
    Ok(AnalysisOutcome {
        markdown,
        model,
        detected_format: parsed.detected_format,
        format_name: parsed.format_name,
        input_tokens: token_usage.input_tokens as u64,
        output_tokens: token_usage.output_tokens as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elem(name: &str, element_type: &str) -> ProcessElement {
        ProcessElement {
            name: name.to_string(),
            element_type: element_type.to_string(),
        }
    }

    // ── agent_key ────────────────────────────────────────────────────────────

    #[test]
    fn agent_key_lowercases_alphanumerics_and_replaces_others_with_underscore() {
        assert_eq!(agent_key("Actor Agent"), "actor_agent");
        assert_eq!(agent_key("Reporter"), "reporter");
        assert_eq!(agent_key("Flow-2"), "flow_2");
    }

    #[test]
    fn agent_key_trims_leading_and_trailing_underscores() {
        // Surrounding whitespace and punctuation become underscores; trim_matches('_')
        // strips them at the edges.
        assert_eq!(agent_key("  Actor!  "), "actor");
        assert_eq!(agent_key("--Flow--"), "flow");
    }

    #[test]
    fn agent_key_collapses_runs_of_non_alphanum_into_single_underscore() {
        // Two-character separator run.
        assert_eq!(agent_key("Actor  Agent"), "actor_agent");
        // Three-character run — regression guard: the previous implementation
        // used `String::replace("__", "_")` which is single-pass, so triple
        // runs left a double underscore in the result.
        assert_eq!(agent_key("Actor   Agent"), "actor_agent");
        // Mixed separator types in a longer run all collapse to one underscore.
        assert_eq!(agent_key("A - / - B"), "a_b");
    }

    #[test]
    fn agent_key_treats_non_ascii_chars_as_separators() {
        // is_ascii_alphanumeric() is false for é → becomes underscore. Trailing
        // underscores then get trimmed away, so "Café" → "caf".
        assert_eq!(agent_key("Café"), "caf");
        // Non-ASCII *between* alphanumerics survives as a single underscore.
        assert_eq!(agent_key("nai\u{00ef}ve"), "nai_ve");
    }

    #[test]
    fn agent_key_returns_empty_string_for_all_separator_input() {
        assert_eq!(agent_key("   "), "");
        assert_eq!(agent_key("---"), "");
    }

    // ── strip_code_fences ────────────────────────────────────────────────────

    #[test]
    fn strip_code_fences_returns_input_unchanged_when_no_fence() {
        assert_eq!(strip_code_fences("hello world"), "hello world");
        assert_eq!(strip_code_fences("  hello world  "), "hello world");
    }

    #[test]
    fn strip_code_fences_handles_markdown_language_tag() {
        let raw = "```markdown\n# Title\n\nbody\n```";
        let stripped = strip_code_fences(raw);
        assert_eq!(stripped, "# Title\n\nbody");
    }

    #[test]
    fn strip_code_fences_handles_md_short_alias() {
        let raw = "```md\n# Title\n```";
        let stripped = strip_code_fences(raw);
        assert_eq!(stripped, "# Title");
    }

    #[test]
    fn strip_code_fences_handles_bare_triple_backtick() {
        let raw = "```\nplain content\n```";
        let stripped = strip_code_fences(raw);
        assert_eq!(stripped, "plain content");
    }

    #[test]
    fn strip_code_fences_strips_only_outer_fence_pair() {
        // Inner backticks inside the body should survive — only the outer pair
        // is removed because trim_end_matches strips one trailing "```".
        let raw = "```markdown\nA `code` snippet\n```";
        let stripped = strip_code_fences(raw);
        assert!(stripped.contains("`code`"));
    }

    // ── normalize_markdown_symbols ──────────────────────────────────────────

    #[test]
    fn normalize_markdown_symbols_replaces_latex_right_arrows() {
        let raw = concat!(
            "* StartEvent\\_Customer ${\\rightarrow}$ Activity\\_PlaceOrder\n",
            "* Activity\\_ProcessOrder $\\rightarrow$ Activity\\_DeliverGoods\n",
            "* Gateway\\_A \\(\\rightarrow\\) Gateway\\_B\n",
            "* Gateway\\_B \\rightarrow EndEvent\\_Success"
        );

        let normalized = normalize_markdown_symbols(raw);

        assert!(normalized.contains("StartEvent_Customer → Activity_PlaceOrder"));
        assert!(normalized.contains("Activity_ProcessOrder → Activity_DeliverGoods"));
        assert!(normalized.contains("Gateway_A → Gateway_B"));
        assert!(normalized.contains("Gateway_B → EndEvent_Success"));
        assert!(!normalized.contains("\\rightarrow"));
        assert!(!normalized.contains("\\_"));
    }

    // ── compress_text ────────────────────────────────────────────────────────

    #[test]
    fn compress_text_strips_trailing_whitespace_per_line_and_outer_padding() {
        let raw = "\n\n  line one    \n  line two\t\n\n";
        let compressed = compress_text(raw);
        // Outer blank lines + outer leading whitespace removed, but per-line
        // *leading* whitespace is preserved (only trim_end is applied per line).
        assert_eq!(compressed, "line one\n  line two");
    }

    #[test]
    fn compress_text_returns_empty_for_whitespace_only_input() {
        assert_eq!(compress_text("   \n\n\t\n"), "");
    }

    // ── normalize_bullets ────────────────────────────────────────────────────

    #[test]
    fn normalize_bullets_returns_empty_string_for_empty_slice() {
        let out = normalize_bullets(&[]);
        assert_eq!(out, "");
    }

    #[test]
    fn normalize_bullets_emits_one_starred_line_per_item() {
        let items = vec!["Customer".to_string(), "Cashier".to_string()];
        let out = normalize_bullets(&items);
        assert_eq!(out, "* Customer\n* Cashier");
    }

    // ── normalize_elements ───────────────────────────────────────────────────

    #[test]
    fn normalize_elements_uses_explicit_type_when_provided() {
        let items = vec![elem("Receive Order", "userTask")];
        let out = normalize_elements(&items, "Task");
        assert_eq!(out, "* **Receive Order** (Type: userTask)");
    }

    #[test]
    fn normalize_elements_falls_back_to_default_type_when_blank_or_whitespace() {
        // Hits the .trim().is_empty() branch (line 67) for both fully-empty
        // and whitespace-only element_type values.
        let items = vec![elem("Bare", ""), elem("Spaces", "   ")];
        let out = normalize_elements(&items, "Task");
        assert!(out.contains("**Bare** (Type: Task)"));
        assert!(out.contains("**Spaces** (Type: Task)"));
    }

    // ── build_sections ───────────────────────────────────────────────────────

    fn empty_parsed() -> ParsedProcess {
        ParsedProcess {
            format_name: "JSON Workflow".to_string(),
            title: "Demo Process".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn build_sections_uses_defaults_when_all_notes_empty() {
        let parsed = empty_parsed();
        let sections = build_sections(&parsed, "", "   ", "");
        // Each "" / whitespace-only note → corresponding default_* helper used.
        assert!(sections.overview.contains("Demo Process"));
        assert!(sections.process_logic.starts_with("1. No explicit task"));
        assert!(sections.summary.contains("0 task(s)"));
        // Empty reporter note → no extra "Reporter notes were incorporated" line.
        assert!(!sections.summary.contains("Reporter notes were incorporated"));
        assert_eq!(sections.title, "Demo Process");
    }

    #[test]
    fn build_sections_uses_provided_notes_when_non_empty() {
        let parsed = empty_parsed();
        let sections = build_sections(
            &parsed,
            "  Custom structure overview  ",
            "1. Step A\n2. Step B",
            "Reporter MD body",
        );
        // Overview / process_logic come from the trimmed inputs, not defaults.
        assert_eq!(sections.overview, "Custom structure overview");
        assert!(sections.process_logic.contains("Step A"));
        // Non-empty reporter markdown triggers the appended reporter line.
        assert!(sections.summary.contains("Reporter notes were incorporated"));
    }

    // ── build_messages ───────────────────────────────────────────────────────

    #[test]
    fn build_messages_emits_system_and_user_with_task_and_context() {
        let agent = AnalyserAgentConfig {
            name: "Actor".to_string(),
            instructions: "follow the rules".to_string(),
        };
        let messages = build_messages(&agent, "task body", "ctx body");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "follow the rules");
        assert_eq!(messages[1]["role"], "user");
        let user_content = messages[1]["content"].as_str().unwrap();
        assert!(user_content.contains("Task:\ntask body"));
        assert!(user_content.contains("Context:\nctx body"));
    }

    // ── attach_xml_if_needed ─────────────────────────────────────────────────

    #[test]
    fn attach_xml_if_needed_sets_raw_xml_for_bpmn_format() {
        let mut parsed = ParsedProcess::default();
        parsed.detected_format = "BPMN_XML".to_string();
        let mut model = simulator_domain::model::ProcessModel::default();
        attach_xml_if_needed(&parsed, "<bpmn/>", &mut model);
        assert_eq!(model.raw_xml.as_deref(), Some("<bpmn/>"));
    }

    #[test]
    fn attach_xml_if_needed_skips_non_bpmn_formats() {
        let mut parsed = ParsedProcess::default();
        parsed.detected_format = "JSON_WORKFLOW".to_string();
        let mut model = simulator_domain::model::ProcessModel::default();
        attach_xml_if_needed(&parsed, "irrelevant", &mut model);
        assert!(model.raw_xml.is_none());
    }

    // ── attach_xml_if_needed: graph extraction (Task 12) ─────────────────────

    fn bpmn_xml_with_loop() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P">
    <bpmn:startEvent id="S"/>
    <bpmn:task id="A"/>
    <bpmn:exclusiveGateway id="GW"/>
    <bpmn:task id="B"/>
    <bpmn:endEvent id="E"/>
    <bpmn:sequenceFlow id="F1" sourceRef="S"  targetRef="A"/>
    <bpmn:sequenceFlow id="F2" sourceRef="A"  targetRef="GW"/>
    <bpmn:sequenceFlow id="F3" sourceRef="GW" targetRef="B"  name="No"/>
    <bpmn:sequenceFlow id="F4" sourceRef="B"  targetRef="GW"/>
    <bpmn:sequenceFlow id="F5" sourceRef="GW" targetRef="E"  name="Yes"/>
  </bpmn:process>
</bpmn:definitions>"#
    }

    #[test]
    fn attach_xml_populates_graph_for_bpmn_xml_format() {
        let parsed = ParsedProcess {
            detected_format: "BPMN_XML".to_string(),
            ..Default::default()
        };
        let mut model = simulator_domain::model::ProcessModel::default();
        attach_xml_if_needed(&parsed, bpmn_xml_with_loop(), &mut model);
        assert!(model.raw_xml.is_some(), "raw_xml populated");
        assert!(model.graph.is_some(), "graph populated for BPMN_XML format");
        let g = model.graph.as_ref().unwrap();
        assert_eq!(g.nodes.len(), 5);
        assert_eq!(g.edges.len(), 5);
    }

    #[test]
    fn attach_xml_skips_graph_for_non_bpmn_format() {
        let parsed = ParsedProcess {
            detected_format: "MARKDOWN".to_string(),
            ..Default::default()
        };
        let mut model = simulator_domain::model::ProcessModel::default();
        attach_xml_if_needed(&parsed, "# A markdown report", &mut model);
        assert!(model.raw_xml.is_none(), "raw_xml not set for non-BPMN");
        assert!(model.graph.is_none(), "graph not set for non-BPMN");
    }

    #[test]
    fn attach_xml_handles_malformed_xml_gracefully() {
        // Malformed XML must not panic — graph stays None, raw_xml stays set
        // (the markdown is the source of truth even when XML is broken).
        let parsed = ParsedProcess {
            detected_format: "BPMN_XML".to_string(),
            ..Default::default()
        };
        let mut model = simulator_domain::model::ProcessModel::default();
        attach_xml_if_needed(&parsed, "<not-closed", &mut model);
        assert!(model.raw_xml.is_some(), "raw_xml still set even when XML malformed");
        assert!(model.graph.is_none(), "graph stays None on parse failure");
    }

    #[test]
    fn attach_xml_against_real_business_xml_sample() {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let xml_path =
            std::path::Path::new(manifest_dir).join("../../Analyser/XMLs/business.xml");
        let xml = std::fs::read_to_string(&xml_path)
            .expect("Analyser/XMLs/business.xml should exist for integration tests");
        let parsed = ParsedProcess {
            detected_format: "BPMN_XML".to_string(),
            ..Default::default()
        };
        let mut model = simulator_domain::model::ProcessModel::default();
        attach_xml_if_needed(&parsed, &xml, &mut model);
        let g = model.graph.expect("real BPMN XML should produce a graph");

        // The exact node count depends on the file but should be > 5.
        assert!(g.nodes.len() >= 10, "business.xml has at least 10 nodes; got {}", g.nodes.len());

        // business.xml has two exclusive gateways: Gateway_ContractReview and Gateway_QualityInspection.
        let xor_count = g.nodes.iter().filter(|n| n.kind == simulator_domain::topology::NodeKind::ExclusiveGateway).count();
        assert_eq!(xor_count, 2, "business.xml has exactly 2 exclusive gateways");

        // Loop-back edges should be detected (the modify-contract → contract-review back-edge).
        let loops = simulator_domain::topology::detect_loop_back_edges(&g);
        assert!(!loops.is_empty(), "business.xml has at least one loop-back edge");
    }

    // ── run_agent_stage whitespace-chunk preservation ────────────────────────

    /// Regression for the analyser-overview newline bug. The LLM stream emits
    /// chunks at arbitrary byte boundaries; some chunks contain only
    /// whitespace (the `\n\n` between markdown sections). An earlier filter
    /// of `if !chunk.trim().is_empty()` around BOTH the UI emit AND the
    /// response accumulator dropped those whitespace chunks, gluing
    /// `section text## Next Heading` together in the rendered output.
    #[tokio::test]
    async fn run_agent_stage_preserves_whitespace_only_chunks_in_response() {
        use simulator_domain::ports::llm::{
            CategorizedModels, ChatStream, EmbeddingVector,
        };
        use std::pin::Pin;

        struct MultiChunkLlm {
            chunks: Vec<String>,
        }

        impl LlmClient for MultiChunkLlm {
            fn chat_stream(
                &self,
                _messages: Vec<ChatMessage>,
                _options: ChatOptions,
            ) -> Pin<Box<dyn std::future::Future<Output = Result<ChatStream>> + Send + '_>> {
                let owned: Vec<Result<String>> =
                    self.chunks.iter().map(|c| Ok(c.clone())).collect();
                Box::pin(async move {
                    let stream = futures_util::stream::iter(owned);
                    Ok(Box::pin(stream) as ChatStream)
                })
            }

            fn embed(
                &self,
                _text: &str,
            ) -> Pin<Box<dyn std::future::Future<Output = Result<EmbeddingVector>> + Send + '_>> {
                Box::pin(async { Ok(vec![]) })
            }

            fn list_models(
                &self,
            ) -> Pin<Box<dyn std::future::Future<Output = Result<CategorizedModels>> + Send + '_>>
            {
                Box::pin(async {
                    Ok(CategorizedModels {
                        inference: vec![],
                        embedding: vec![],
                    })
                })
            }
        }

        let llm = MultiChunkLlm {
            // Mimics Ollama's chunking: heading text, then a whitespace-only
            // separator chunk, then the next heading. Real Ollama frequently
            // emits whitespace-only chunks between tokens.
            chunks: vec![
                "Section A body.".to_string(),
                "\n\n".to_string(),
                "## Section B\n".to_string(),
                "Section B body.".to_string(),
            ],
        };
        let agent = AnalyserAgentConfig {
            name: "Test".to_string(),
            instructions: "be brief".to_string(),
        };
        let output_sink: OutputSink = Arc::new(|_| {});
        let status_sink: StatusSink = Arc::new(|_| {});
        let response = run_agent_stage(
            &llm,
            &agent,
            "structure",
            "test task",
            "test context",
            output_sink,
            status_sink,
            Arc::new(Mutex::new(TokenUsage::default())),
        )
        .await
        .expect("run_agent_stage succeeds with multi-chunk fake llm");

        assert_eq!(
            response, "Section A body.\n\n## Section B\nSection B body.",
            "whitespace-only chunks must be preserved so section headings stay on their own line"
        );
    }
}
