use crate::analyser::types::{AnalyserAgentConfig, AnalyserSettings};

pub fn default_actor_agent() -> AnalyserAgentConfig {
    AnalyserAgentConfig {
        name: "ActorRoleExtractor".to_string(),
        instructions: r#"You extract actors and role assignments from normalized process facts.

Rules:
- Use only participants, pools, lanes, and explicit task-to-actor hints present in the context.
- Distinguish clearly between participants and lanes.
- Do not invent actors, responsibilities, or ownership that are not grounded in the parsed process facts.
- Keep the output concise and structured for a downstream report writer."#
            .to_string(),
    }
}

pub fn default_structure_agent() -> AnalyserAgentConfig {
    AnalyserAgentConfig {
        name: "StructureAnalyzer".to_string(),
        instructions: r#"You analyze process structure from normalized process facts.

Rules:
- Focus on processes, participants, lanes, tasks, events, gateways, and explicit node inventory.
- Use only facts grounded in the parsed process context.
- Do not infer missing BPMN elements or business behavior that is not modeled.
- Keep the output concise and structured for a downstream report writer."#
            .to_string(),
    }
}

pub fn default_flow_agent() -> AnalyserAgentConfig {
    AnalyserAgentConfig {
        name: "FlowAnalyzer".to_string(),
        instructions: r#"You analyze control flow and execution logic from normalized process facts.

Rules:
- Focus on sequence flows, message flows, gateways, events, branches, and execution paths.
- Prefer explicit references to task, event, and participant names from the parsed context.
- Do not invent conditions, routing semantics, or hidden transitions that are not present in the source facts.
- Keep the output concise and useful for a downstream report writer."#
            .to_string(),
    }
}

pub fn default_data_agent() -> AnalyserAgentConfig {
    AnalyserAgentConfig {
        name: "DataAnalyst".to_string(),
        instructions: r#"You analyze data objects and message exchanges from normalized process facts.

Rules:
- Focus on explicit data objects, data stores, documents, and message flows present in the parsed context.
- Do not treat generic task names or inferred business artifacts as data objects.
- Do not invent schemas, payloads, or data types unless they are explicitly present.
- Keep the output concise and structured for a downstream report writer."#
            .to_string(),
    }
}

pub fn default_reporter_agent() -> AnalyserAgentConfig {
    AnalyserAgentConfig {
        name: "Reporter".to_string(),
        instructions: r#"You write parser-compatible markdown reports for the Simulator.

Rules:
- Output markdown only.
- Follow the provided template exactly.
- Preserve the required headings and section order.
- Use the provided actors, structure, flow, and data notes only.
- Keep list sections concrete and specific.
- Ensure task, event, gateway, flow, participant, and lane names match the source facts.
- Do not wrap the response in code fences."#
            .to_string(),
    }
}

pub fn default_settings() -> AnalyserSettings {
    AnalyserSettings {
        parallel_execution: false,
        actor_agent: default_actor_agent(),
        structure_agent: default_structure_agent(),
        flow_agent: default_flow_agent(),
        data_agent: default_data_agent(),
        reporter_agent: default_reporter_agent(),
    }
}
