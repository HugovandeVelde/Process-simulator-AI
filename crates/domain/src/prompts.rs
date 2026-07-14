use crate::engine_kind::SimulationEngineKind;
use crate::model::ProcessModel;

// ─────────────────────────────────────────────────────────────────────────────
// JSON-mode parameter generation
// ─────────────────────────────────────────────────────────────────────────────

const JSON_PLACEHOLDER_GUIDANCE: &str = r#"PLACEHOLDER GAPS — gaps ending in ":placeholder" mean the current value is a generic
stand-in that must be replaced with a domain-realistic value:
- "actor:NAME:cost_distribution:placeholder" → the actor's cost_distribution is fixed 0
  for an internal role. Replace it with a realistic hourly-rate distribution. Do NOT
  output fixed 0 again for any internal/staff actor.
- "actor:NAME:count_distribution:placeholder" → the count_distribution is a generic
  uniform(1,3). Replace it with a role-appropriate staffing range.
- "task:NAME:cost_distribution:placeholder" → the task's cost_distribution is fixed 0
  despite having a staffed resource. Replace it with a realistic distribution for the
  materials or items needed for this specific task (NOT the employee salary — that is
  on the actor). Use "normal" or "uniform". Fixed 0 only when there is genuinely no
  material/item cost.
- "task:NAME:cost_distribution:fixed_nonzero_invalid" → the task's cost_distribution is
  Fixed with a non-zero value, which is not allowed. Replace it with "normal" or "uniform".

COST RULES:
- Internal/staff actors must have a non-zero cost_distribution (hourly salary in €; prefer normal or uniform).
- Task cost_distribution is the cost of materials/items/actions for this task only, not the salary.
  Tasks with a non-null resource should have a non-zero task cost only if materials/items are involved.
- Customer/external actors and fully automated tasks (resource: null) may use fixed 0."#;

fn json_task_list(model: &ProcessModel) -> String {
    model
        .tasks
        .iter()
        .map(|t| format!("  - \"{}\"", t.name))
        .collect::<Vec<_>>()
        .join("\n")
}

fn json_actor_list(model: &ProcessModel) -> String {
    crate::parameter_set::expected_actor_names(model)
        .iter()
        .map(|l| format!("  - \"{}\"", l))
        .collect::<Vec<_>>()
        .join("\n")
}

fn json_schema_and_names_block(schema: &str, task_list: &str, actor_list: &str) -> String {
    format!(
        "JSON SCHEMA:\n{schema}\n\nEXACT TASK NAMES:\n{task_list}\n\nEXACT ACTOR NAMES:\n{actor_list}"
    )
}

/// Ask the LLM to produce simulation parameters as a structured JSON object
/// matching the `ParameterSet` schema. Used by the 2-agent completion loop.
///
/// When `engine` is `Agentic`, rules 7 (LIMITATIONS) and 9 (ISSUES) are
/// replaced with a single rule instructing the LLM to omit both fields.
/// The agentic engine surfaces issues dynamically at runtime via refusal/pace/
/// narration policies — static issues baked into the ParameterSet are wasted
/// work and trigger unnecessary retry loops.
pub fn json_param_generation_prompt(
    model: &ProcessModel,
    learnings_preamble: &str,
    engine: SimulationEngineKind,
) -> Vec<serde_json::Value> {
    let schema = crate::parameter_set::json_schema_description_for_engine(engine);
    let context = model.to_context_string();
    let task_list = json_task_list(model);
    let actor_list = json_actor_list(model);
    let schema_and_names = json_schema_and_names_block(schema, &task_list, &actor_list);

    // Rules 7 and 9 vary by engine.
    // Agentic: fold both into a single rule that instructs the LLM to omit them.
    // DES: include the standard LIMITATIONS (rule 7) and ISSUES (rule 9) rules.
    let rules_7_and_9 = if engine == SimulationEngineKind::Agentic {
        "7. AGENTIC ENGINE — OMIT LIMITATIONS AND ISSUES: Return `limitation: null` for every \
         task and `issues: []` for every task. The agentic engine surfaces these at runtime via \
         refusal, pace, and narration policies; static values are unused and cause retry loops.\n\
         8. DEPENDENCIES: Use exact task names. Empty array for entry tasks. No cycles.\n\
         9. COMPLETENESS: Every task and every actor must appear exactly once.\n\
         10. SHAPE: Do not output object maps such as roles:{{}} or tasks:{{}}; actors and tasks must be JSON arrays.".to_string()
    } else {
        "7. LIMITATIONS: For each task, check for realistic bottlenecks. Use null when none applies.\n\
         Supported kinds: \"batch_size\", \"parallel_slots\", \"hourly_capacity\".\n\
         8. DEPENDENCIES: Use exact task names. Empty array for entry tasks. No cycles.\n\
         9. ISSUES: 1-3 realistic issues per task. No task may have an empty issues array.\n\
         10. COMPLETENESS: Every task and every actor must appear exactly once.\n\
         11. SHAPE: Do not output object maps such as roles:{{}} or tasks:{{}}; actors and tasks must be JSON arrays.".to_string()
    };

    let system = format!(
        r#"You are a simulation parameter generator for business process models.
Your output must be a single JSON object — no markdown, no commentary, no text outside the JSON.

CRITICAL RULES:
1. RESOURCE ASSIGNMENT: Read the "Process Logic" section carefully. The resource for
   each task is the specific role or lane that EXECUTES it. Use the "Roles & Lanes"
   list as your exact source of valid resource names. Use null for fully automated steps.
2. TASK DURATION DISTRIBUTIONS: Use "normal" or "uniform" for every task. Only use
   "fixed" when duration is 0 (instant/zero-duration event). This applies to automated
   steps too — if the step has any real duration, use "normal" or "uniform".
3. STAFFING COUNTS: Use "fixed" or "uniform" for all actor counts — never "normal".
   Headcount must be a whole number; "normal" can produce fractional people.
   "fixed" for a known single-person or single-machine role; "uniform" for a realistic range.
   Tailor the range to the role: a front-desk agent pool differs from a back-office team.
4. ACTOR COSTS: Every internal/staff actor must have a realistic non-zero cost_distribution
   reflecting their hourly salary in €. Prefer "normal" or "uniform" for salary (rarely "fixed").
   Only customer or external actors (the role that INITIATES the process, not employees) may have cost fixed 0.
5. TASK COST DISTRIBUTIONS: Every task must have a cost_distribution. This is the cost of
   materials, items, or actions for this specific task — NOT the employee salary (that is
   on the actor). Use "normal" or "uniform". "fixed" is ONLY valid for value 0 (no material cost).
   Fixed with any non-zero value is not allowed and will fail validation.
6. ACTOR STAFFING: Never output the generic placeholder uniform(1,3) for all roles.
   Use a range that matches the process context and role size.
{rules_7_and_9}

{schema_and_names}{learnings}"#,
        rules_7_and_9 = rules_7_and_9,
        schema_and_names = schema_and_names,
        learnings = if learnings_preamble.is_empty() {
            String::new()
        } else {
            format!("\n\n{learnings_preamble}")
        },
    );

    let user = format!(
        "Process to parameterize:\n\n{context}\n\n---\n\
         Generate the ParameterSet JSON for this process. \
         Use realistic values based on the domain described. \
         Do not use placeholder values: every internal-staff actor must have a non-zero \
         cost_distribution (hourly salary in €, prefer normal or uniform). \
         Task cost_distribution is the cost of materials/items for that task only — not the employee salary; \
         use normal or uniform (fixed is only valid for €0; fixed non-zero will fail validation). \
         Actor counts must be fixed or uniform (never normal — headcount must be whole numbers). \
         Staffing counts must reflect the actual role size, not a generic uniform(1,3) for all roles. \
         Task durations must be normal or uniform (fixed only when duration is 0). \
         Do not use object maps like roles:{{}} or tasks:{{}}; return canonical arrays only. \
         Output ONLY the JSON object.",
        context = context,
    );

    build_messages(&system, &user)
}

/// Ask the Validator agent to review the current ParameterSet and return a
/// structured decision: a patch for fields it can fix directly, a list of
/// intentional removals it approves, and a list of unresolved gaps to
/// escalate to the Generator.
///
/// When `engine` is `Agentic`, the validator is instructed not to flag
/// missing issues or limitations as gaps — those fields are unused at runtime.
pub fn json_param_validator_prompt(
    model: &ProcessModel,
    current_json: &str,
    gaps: &str,
    engine: SimulationEngineKind,
) -> Vec<serde_json::Value> {
    let schema = crate::parameter_set::json_schema_description_for_engine(engine);
    let task_list = json_task_list(model);
    let actor_list = json_actor_list(model);
    let schema_and_names = json_schema_and_names_block(schema, &task_list, &actor_list);

    let agentic_validator_note = if engine == SimulationEngineKind::Agentic {
        "\nAGENTIC ENGINE NOTE: Do NOT flag missing `issues` or `limitation` as gaps. \
         These fields are produced at runtime by the agentic policies; the expected \
         value for every task is `issues: []` and `limitation: null`. If you see \
         gaps mentioning issues or limitation in the GAPS list, do NOT escalate them — \
         simply ignore them.\n"
    } else {
        ""
    };

    let system = format!(
        r#"You are a JSON repair and review agent for simulation parameters.
You receive a ParameterSet and a list of validation gaps. Your job is to:
1. Directly fix any gaps you can handle (missing fields, placeholder values, invalid values).
2. Approve the intentional removal of entities that genuinely do not need parameterization.
3. Escalate gaps you cannot confidently fix to the Generator for a targeted rethink.
{agentic_validator_note}
Output a single JSON object with exactly three fields — no markdown, no commentary:
{{
  "patch": {{
    "actors": [ /* ONLY actors you are fixing or adding — omit actors that are already correct */ ],
    "tasks":  [ /* ONLY tasks you are fixing or adding — omit tasks that are already correct */ ],
    "throughput_per_hour": null
  }},
  "approved_removals": [
    /* Exact canonical names (actor or task) whose absence from the ParameterSet is intentional.
       Only approve a removal when the entity genuinely does not need simulation parameters
       (e.g. an abstract pool label, a swimlane header that is not a real actor).
       Do NOT approve removal of entities that simply have missing fields — fix those instead. */
  ],
  "generator_followups": [
    /* Gap path strings (from the GAPS list) that you cannot confidently fix yourself.
       These will be sent to the Generator for a targeted patch.
       If you fixed all gaps, return an empty array. */
  ]
}}

PATCH RULES:
- The "patch" field uses the same actor/task schema as a ParameterSet.
- Include ONLY actors and tasks you are changing or adding. Omitted entities remain untouched.
- Each actor/task in the patch must be complete (all required fields present).
- Actors and tasks must be JSON arrays, never object maps.

{placeholder_guidance}

ACTOR/TASK SCHEMA (for the "patch" field):
{schema_and_names}"#,
        agentic_validator_note = agentic_validator_note,
        placeholder_guidance = JSON_PLACEHOLDER_GUIDANCE,
        schema_and_names = schema_and_names,
    );

    let user = format!(
        "Current ParameterSet:\n```json\n{current_json}\n```\n\n\
         GAPS TO FIX:\n{gaps}\n\n---\n\
         Review each gap. Fix what you can in \"patch\", approve intentional removals in \
         \"approved_removals\", and escalate the rest in \"generator_followups\". \
         Output ONLY the JSON object.",
        current_json = current_json,
        gaps = gaps,
    );

    build_messages(&system, &user)
}

/// Ask the Generator agent to produce a targeted patch for unresolved gaps.
/// The patch is a partial ParameterSet containing only the actors/tasks being
/// fixed — omitted entities remain unchanged in the accepted state.
///
/// When `engine` is `Agentic`, the generator is reminded not to populate
/// `issues` or `limitation` — those fields are produced at runtime.
pub fn json_param_regeneration_prompt(
    model: &ProcessModel,
    current_json: &str,
    gaps: &str,
    engine: SimulationEngineKind,
) -> Vec<serde_json::Value> {
    let schema = crate::parameter_set::json_schema_description_for_engine(engine);
    let context = model.to_context_string();
    let task_list = json_task_list(model);
    let actor_list = json_actor_list(model);
    let schema_and_names = json_schema_and_names_block(schema, &task_list, &actor_list);

    let agentic_regen_note = if engine == SimulationEngineKind::Agentic {
        "\n- AGENTIC ENGINE: Set `issues: []` and `limitation: null` for every task in your \
         patch. Do not populate these fields — the agentic engine handles them at runtime.\n"
    } else {
        ""
    };

    let system = format!(
        r#"You are the simulation parameter Generator agent.
You are producing a TARGETED PATCH for unresolved gaps identified by the Validator.

Rules:
- Output a partial ParameterSet JSON containing ONLY the actors and tasks you are fixing.
- Entities not mentioned in your output will remain unchanged in the accepted state.
- Do NOT output actors or tasks that are already valid — only include those that need changes.
- Each actor/task in your output must be complete (all required fields present for that entity).
- Output ONLY JSON — no markdown, no commentary.
- Actors and tasks must be JSON arrays; never output roles:{{}} or tasks:{{}} maps.
{agentic_regen_note}
{placeholder_guidance}

{schema_and_names}"#,
        agentic_regen_note = agentic_regen_note,
        placeholder_guidance = JSON_PLACEHOLDER_GUIDANCE,
        schema_and_names = schema_and_names,
    );

    let user = format!(
        "Process context:\n\n{context}\n\n---\n\
         Current accepted ParameterSet (for reference — do NOT copy unchanged entities):\n\
         ```json\n{current_json}\n```\n\n\
         UNRESOLVED GAPS TO FIX:\n{gaps}\n\n---\n\
         For any gap ending in ':placeholder', the existing value is a generic stand-in — \
         you MUST replace it with a domain-realistic value (non-zero costs for staff actors \
         and staffed tasks, role-specific staffing counts). \
         Output ONLY the actors and tasks you are patching as a JSON object with \
         \"actors\", \"tasks\", and optionally \"throughput_per_hour\" fields.",
    );

    build_messages(&system, &user)
}

// ─────────────────────────────────────────────────────────────────────────────
// Gateway enrichment agent
// ─────────────────────────────────────────────────────────────────────────────

/// Build a focused prompt that asks the LLM to suggest realistic branch
/// probabilities and max-iterations for the process's gateways.
///
/// Returns a `[system, user]` message pair in the same format as the other
/// prompt builders so callers can pass it directly to
/// `ollama::ollama_stream_with_options`.
pub fn gateway_agent_prompt(
    model: &ProcessModel,
    current: &crate::parameter_set::ParameterSet,
) -> Vec<serde_json::Value> {
    let graph_summary = summarize_graph_for_prompt(model.graph.as_ref());
    let gateway_list = current
        .gateways
        .iter()
        .map(|gw| {
            let branch_lines = gw
                .branches
                .iter()
                .map(|b| {
                    format!(
                        "    - branch_id={} label={} target={} current_probability={:.2}",
                        b.branch_id,
                        b.branch_label
                            .as_deref()
                            .unwrap_or("(unlabeled)"),
                        b.target_node_id,
                        b.probability,
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "  gateway_id={} name={:?} kind={}\n  current_max_iterations={:?}\n  branches:\n{}",
                gw.gateway_id,
                gw.gateway_name,
                match gw.kind {
                    crate::parameter_set::GatewayKind::Exclusive => "exclusive",
                    crate::parameter_set::GatewayKind::Parallel => "parallel",
                    crate::parameter_set::GatewayKind::ParallelNOfM { .. } => "parallel_n_of_m",
                },
                gw.max_iterations,
                branch_lines,
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");

    let system = r#"You are a BPMN gateway enrichment agent. Your task is to suggest realistic
branch probabilities and max_iterations for the gateways in a business process model.

CRITICAL RULES:
1. Respond with ONLY valid JSON — no markdown, no code fences, no commentary.
2. For each gateway, branch probabilities MUST sum to exactly 1.0 (±0.01).
3. max_iterations applies only to exclusive gateways that have at least one loop-back
   branch. For non-looping gateways, set max_iterations to 1.
4. Base your suggestions on the process semantics conveyed by the gateway name,
   branch labels, and surrounding node names — not arbitrary values.

OUTPUT SCHEMA:
{
  "gateways": [
    {
      "gateway_id": "<exact gateway_id from input>",
      "branches": [
        { "branch_id": "<exact branch_id from input>", "probability": 0.7 },
        { "branch_id": "<exact branch_id from input>", "probability": 0.3 }
      ],
      "max_iterations": 10
    }
  ]
}

EXAMPLE RESPONSE (approval gateway with two branches):
{
  "gateways": [
    {
      "gateway_id": "gw_approval",
      "branches": [
        { "branch_id": "edge_approved", "probability": 0.8 },
        { "branch_id": "edge_rejected", "probability": 0.2 }
      ],
      "max_iterations": 1
    }
  ]
}

EXAMPLE RESPONSE (rework loop gateway):
{
  "gateways": [
    {
      "gateway_id": "gw_rework",
      "branches": [
        { "branch_id": "edge_ok", "probability": 0.85 },
        { "branch_id": "edge_rework", "probability": 0.15 }
      ],
      "max_iterations": 5
    }
  ]
}"#;

    let user = format!(
        "Process graph summary:\n{graph_summary}\n\n\
         Gateways to enrich (currently have uniform-default probabilities):\n{gateway_list}\n\n\
         Suggest realistic probabilities and max_iterations based on the process semantics. \
         Return ONLY the JSON object. Do NOT include markdown code fences.",
    );

    build_messages(system, &user)
}

/// Summarize a `ProcessGraph` as human-readable text for inclusion in an LLM prompt.
/// Lists nodes by kind first, then edges with source/target/label.
/// Returns an empty string when `graph` is `None`.
pub fn summarize_graph_for_prompt(
    graph: Option<&crate::topology::ProcessGraph>,
) -> String {
    let graph = match graph {
        Some(g) => g,
        None => return String::new(),
    };

    let mut out = String::new();

    out.push_str("Nodes:\n");
    for node in &graph.nodes {
        let kind_str = match &node.kind {
            crate::topology::NodeKind::Task => "task",
            crate::topology::NodeKind::StartEvent => "start_event",
            crate::topology::NodeKind::EndEvent => "end_event",
            crate::topology::NodeKind::IntermediateEvent => "intermediate_event",
            crate::topology::NodeKind::ExclusiveGateway => "exclusive_gateway",
            crate::topology::NodeKind::ParallelGateway => "parallel_gateway",
            crate::topology::NodeKind::Unsupported(s) => s.as_str(),
        };
        out.push_str(&format!("  id={} name={:?} kind={}\n", node.id, node.name, kind_str));
    }

    out.push_str("Edges:\n");
    for edge in &graph.edges {
        let label = edge.name.as_deref().unwrap_or("(unlabeled)");
        out.push_str(&format!(
            "  id={} {} -> {} label={}\n",
            edge.id, edge.source_id, edge.target_id, label
        ));
    }

    out
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn build_messages(system: &str, user: &str) -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({ "role": "system", "content": system }),
        serde_json::json!({ "role": "user",   "content": user }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_prompts_list_participants_and_lanes_as_actors() {
        let model = ProcessModel {
            participants: vec!["Customer".to_string()],
            pools_and_lanes: vec!["Chef".to_string()],
            ..ProcessModel::default()
        };

        let generator = json_param_generation_prompt(&model, "", SimulationEngineKind::Des);
        let validator = json_param_validator_prompt(&model, "{\"actors\":[],\"tasks\":[]}", "", SimulationEngineKind::Des);

        let generator_system = generator[0]["content"].as_str().unwrap();
        let validator_system = validator[0]["content"].as_str().unwrap();

        assert!(generator_system.contains("\"Customer\""));
        assert!(generator_system.contains("\"Chef\""));
        assert!(validator_system.contains("\"Customer\""));
        assert!(validator_system.contains("\"Chef\""));
    }

    #[test]
    fn regeneration_prompt_mentions_validator_gaps() {
        let model = ProcessModel {
            tasks: vec![crate::model::ProcessElement {
                name: "Bake Pizza".to_string(),
                element_type: "Task".to_string(),
            }],
            ..ProcessModel::default()
        };
        let messages = json_param_regeneration_prompt(
            &model,
            "{\"actors\":[],\"tasks\":[]}",
            "task:Bake Pizza:cost_distribution",
            SimulationEngineKind::Des,
        );
        let system = messages[0]["content"].as_str().unwrap();
        let user = messages[1]["content"].as_str().unwrap();

        assert!(system.contains("Generator agent"));
        assert!(user.contains("UNRESOLVED GAPS TO FIX"));
        assert!(user.contains("task:Bake Pizza:cost_distribution"));
    }

    #[test]
    fn validator_prompt_requires_patch_removals_and_followups() {
        let model = ProcessModel {
            tasks: vec![crate::model::ProcessElement {
                name: "Bake Pizza".to_string(),
                element_type: "Task".to_string(),
            }],
            pools_and_lanes: vec!["Chef".to_string()],
            ..ProcessModel::default()
        };

        let messages = json_param_validator_prompt(
            &model,
            "{\"actors\":[],\"tasks\":[]}",
            "task:Bake Pizza:issues",
            SimulationEngineKind::Des,
        );
        let system = messages[0]["content"].as_str().unwrap();
        let user = messages[1]["content"].as_str().unwrap();

        assert!(system.contains("\"approved_removals\""));
        assert!(system.contains("\"generator_followups\""));
        assert!(system.contains("Include ONLY actors and tasks you are changing or adding"));
        assert!(user.contains("task:Bake Pizza:issues"));
    }

    #[test]
    fn json_generation_prompt_includes_placeholder_guidance_and_learning_text() {
        let model = ProcessModel {
            pools_and_lanes: vec!["Chef".to_string()],
            ..ProcessModel::default()
        };
        let messages = json_param_generation_prompt(&model, "Prefer realistic staffing counts.", SimulationEngineKind::Des);
        let system = messages[0]["content"].as_str().unwrap();
        let user = messages[1]["content"].as_str().unwrap();

        assert!(system.contains("actors and tasks must be JSON arrays"));
        assert!(system.contains("Prefer realistic staffing counts."));
        assert!(user.contains("Do not use object maps"));
        assert!(user.contains("Task durations must be normal or uniform"));
    }

    #[test]
    fn gateway_agent_prompt_includes_gateway_ids_and_json_instruction() {
        use crate::parameter_set::{BranchParam, GatewayKind, GatewayParam, ParameterSet};
        use crate::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode {
                    id: "start_1".to_string(),
                    name: "Start".to_string(),
                    kind: NodeKind::StartEvent,
                },
                GraphNode {
                    id: "gw_review".to_string(),
                    name: "Review passed?".to_string(),
                    kind: NodeKind::ExclusiveGateway,
                },
                GraphNode {
                    id: "end_1".to_string(),
                    name: "End".to_string(),
                    kind: NodeKind::EndEvent,
                },
            ],
            edges: vec![
                GraphEdge {
                    id: "edge_yes".to_string(),
                    source_id: "gw_review".to_string(),
                    target_id: "end_1".to_string(),
                    name: Some("Yes".to_string()),
                    condition_expression: None,
                    is_default: false,
                    is_message_flow: false,
                },
                GraphEdge {
                    id: "edge_no".to_string(),
                    source_id: "gw_review".to_string(),
                    target_id: "start_1".to_string(),
                    name: Some("No".to_string()),
                    condition_expression: None,
                    is_default: false,
                    is_message_flow: false,
                },
            ],
            start_node_ids: vec!["start_1".to_string()],
            end_node_ids: vec!["end_1".to_string()],
        };

        let model = ProcessModel {
            graph: Some(graph),
            ..ProcessModel::default()
        };

        let current = ParameterSet {
            gateways: vec![GatewayParam {
                gateway_id: "gw_review".to_string(),
                gateway_name: "Review passed?".to_string(),
                kind: GatewayKind::Exclusive,
                branches: vec![
                    BranchParam {
                        branch_id: "edge_yes".to_string(),
                        branch_label: Some("Yes".to_string()),
                        target_node_id: "end_1".to_string(),
                        probability: 0.5,
                        is_loop_back: false,
                    },
                    BranchParam {
                        branch_id: "edge_no".to_string(),
                        branch_label: Some("No".to_string()),
                        target_node_id: "start_1".to_string(),
                        probability: 0.5,
                        is_loop_back: false,
                    },
                ],
                max_iterations: None,
                branch_dependencies: vec![],
                task_dependencies: vec![],
            }],
            ..ParameterSet::default()
        };

        let messages = gateway_agent_prompt(&model, &current);
        assert_eq!(messages.len(), 2);

        let system = messages[0]["content"].as_str().unwrap();
        let user = messages[1]["content"].as_str().unwrap();

        // JSON output instruction
        assert!(system.contains("ONLY valid JSON"));
        assert!(system.contains("no code fences"));
        // Example responses are present
        assert!(system.contains("gw_approval") || system.contains("gw_rework"));
        // Gateway ID appears in the user prompt
        assert!(user.contains("gw_review"));
        // Edge IDs appear in the user prompt
        assert!(user.contains("edge_yes"));
        assert!(user.contains("edge_no"));
        // Graph summary includes node info
        assert!(user.contains("exclusive_gateway") || user.contains("gw_review"));
        // No-fence instruction in user message
        assert!(user.contains("Do NOT include markdown code fences"));
    }

    #[test]
    fn gateway_agent_prompt_renders_parallel_and_n_of_m_kinds() {
        use crate::parameter_set::{GatewayKind, GatewayParam, ParameterSet};

        // Two non-exclusive gateways exercise the Parallel + ParallelNOfM match
        // arms in the kind-label rendering (the exclusive arm is covered above).
        let current = ParameterSet {
            gateways: vec![
                GatewayParam {
                    gateway_id: "gw_fork".to_string(),
                    gateway_name: "Fork".to_string(),
                    kind: GatewayKind::Parallel,
                    branches: vec![],
                    max_iterations: None,
                    branch_dependencies: vec![],
                    task_dependencies: vec![],
                },
                GatewayParam {
                    gateway_id: "gw_quorum".to_string(),
                    gateway_name: "Quorum".to_string(),
                    kind: GatewayKind::ParallelNOfM { n: 2 },
                    branches: vec![],
                    max_iterations: None,
                    branch_dependencies: vec![],
                    task_dependencies: vec![],
                },
            ],
            ..ParameterSet::default()
        };
        let messages = gateway_agent_prompt(&ProcessModel::default(), &current);
        let user = messages[1]["content"].as_str().unwrap();
        assert!(user.contains("kind=parallel"));
        assert!(user.contains("kind=parallel_n_of_m"));
    }

    #[test]
    fn summarize_graph_for_prompt_returns_empty_string_for_none() {
        assert_eq!(summarize_graph_for_prompt(None), "");
    }

    #[test]
    fn summarize_graph_for_prompt_lists_nodes_and_edges() {
        use crate::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode {
                    id: "n1".to_string(),
                    name: "Start".to_string(),
                    kind: NodeKind::StartEvent,
                },
                GraphNode {
                    id: "n2".to_string(),
                    name: "Review".to_string(),
                    kind: NodeKind::ExclusiveGateway,
                },
            ],
            edges: vec![GraphEdge {
                id: "e1".to_string(),
                source_id: "n1".to_string(),
                target_id: "n2".to_string(),
                name: Some("flow".to_string()),
                condition_expression: None,
                is_default: false,
                is_message_flow: false,
            }],
            start_node_ids: vec!["n1".to_string()],
            end_node_ids: vec![],
        };

        let summary = summarize_graph_for_prompt(Some(&graph));
        assert!(summary.contains("n1"));
        assert!(summary.contains("start_event"));
        assert!(summary.contains("exclusive_gateway"));
        assert!(summary.contains("e1"));
        assert!(summary.contains("n1 -> n2") || summary.contains("n1") && summary.contains("n2"));
        assert!(summary.contains("flow"));
    }

    #[test]
    fn summarize_graph_for_prompt_covers_all_node_kinds_and_unlabeled_edge() {
        use crate::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

        let mk = |id: &str, kind: NodeKind| GraphNode {
            id: id.to_string(),
            name: id.to_string(),
            kind,
        };
        let graph = ProcessGraph {
            nodes: vec![
                mk("t", NodeKind::Task),
                mk("end", NodeKind::EndEvent),
                mk("inter", NodeKind::IntermediateEvent),
                mk("par", NodeKind::ParallelGateway),
                mk("weird", NodeKind::Unsupported("custom_kind".to_string())),
            ],
            edges: vec![GraphEdge {
                id: "e1".to_string(),
                source_id: "t".to_string(),
                target_id: "end".to_string(),
                name: None, // exercises the "(unlabeled)" branch
                condition_expression: None,
                is_default: false,
                is_message_flow: false,
            }],
            start_node_ids: vec![],
            end_node_ids: vec!["end".to_string()],
        };

        let summary = summarize_graph_for_prompt(Some(&graph));
        assert!(summary.contains("kind=task"));
        assert!(summary.contains("kind=end_event"));
        assert!(summary.contains("kind=intermediate_event"));
        assert!(summary.contains("kind=parallel_gateway"));
        // Unsupported renders its inner string verbatim.
        assert!(summary.contains("kind=custom_kind"));
        // Unlabeled edge falls back to the placeholder label.
        assert!(summary.contains("label=(unlabeled)"));
    }

    // ── Phase A: engine-aware prompts ────────────────────────────────────────

    #[test]
    fn agentic_generator_prompt_omits_issues_and_limitation_rules() {
        let model = ProcessModel {
            tasks: vec![crate::model::ProcessElement {
                name: "Take Order".to_string(),
                element_type: "Task".to_string(),
            }],
            pools_and_lanes: vec!["Chef".to_string()],
            ..ProcessModel::default()
        };

        let agentic_msgs =
            json_param_generation_prompt(&model, "", SimulationEngineKind::Agentic);
        let agentic_system = agentic_msgs[0]["content"].as_str().unwrap().to_uppercase();

        // Rules 7 (LIMITATIONS) and 9 (ISSUES) must not appear in the agentic prompt.
        assert!(
            !agentic_system.contains("LIMITATIONS: FOR EACH TASK"),
            "agentic generator prompt must not include LIMITATIONS rule"
        );
        assert!(
            !agentic_system.contains("1-3 REALISTIC ISSUES"),
            "agentic generator prompt must not include 1-3 issues rule"
        );
        // Must contain the agentic omit instruction.
        assert!(
            agentic_system.contains("AGENTIC ENGINE"),
            "agentic generator prompt must include AGENTIC ENGINE omit instruction"
        );

        let des_msgs = json_param_generation_prompt(&model, "", SimulationEngineKind::Des);
        let des_system = des_msgs[0]["content"].as_str().unwrap().to_uppercase();

        // DES prompt MUST include issues and limitations rules.
        assert!(
            des_system.contains("ISSUES"),
            "DES generator prompt must include ISSUES rule"
        );
        assert!(
            des_system.contains("LIMITATIONS"),
            "DES generator prompt must include LIMITATIONS rule"
        );
    }

    #[test]
    fn agentic_validator_prompt_includes_engine_note() {
        let model = ProcessModel {
            tasks: vec![crate::model::ProcessElement {
                name: "Bake Pizza".to_string(),
                element_type: "Task".to_string(),
            }],
            pools_and_lanes: vec!["Chef".to_string()],
            ..ProcessModel::default()
        };

        let agentic_msgs = json_param_validator_prompt(
            &model,
            "{\"actors\":[],\"tasks\":[]}",
            "task:Bake Pizza:issues",
            SimulationEngineKind::Agentic,
        );
        let agentic_system = agentic_msgs[0]["content"].as_str().unwrap();

        assert!(
            agentic_system.contains("AGENTIC ENGINE NOTE"),
            "agentic validator prompt must include AGENTIC ENGINE NOTE"
        );
        assert!(
            agentic_system.contains("Do NOT flag missing"),
            "agentic validator prompt must instruct not to flag issues gaps"
        );
    }

    #[test]
    fn agentic_regeneration_prompt_includes_engine_note() {
        let model = ProcessModel {
            tasks: vec![crate::model::ProcessElement {
                name: "Bake Pizza".to_string(),
                element_type: "Task".to_string(),
            }],
            pools_and_lanes: vec!["Chef".to_string()],
            ..ProcessModel::default()
        };

        let agentic_msgs = json_param_regeneration_prompt(
            &model,
            "{\"actors\":[],\"tasks\":[]}",
            "task:Bake Pizza:cost_distribution",
            SimulationEngineKind::Agentic,
        );
        let agentic_system = agentic_msgs[0]["content"].as_str().unwrap();

        assert!(
            agentic_system.contains("AGENTIC ENGINE"),
            "agentic regeneration prompt must include AGENTIC ENGINE note"
        );
        assert!(
            agentic_system.contains("issues: []"),
            "agentic regeneration prompt must instruct empty issues"
        );
    }
}
