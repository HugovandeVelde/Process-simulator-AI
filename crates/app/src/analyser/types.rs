use serde::{Deserialize, Serialize};

use simulator_domain::model::ProcessElement;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputFormat {
    BpmnXml,
    JsonWorkflow,
    YamlWorkflow,
}

impl InputFormat {
    pub fn code(self) -> &'static str {
        match self {
            Self::BpmnXml => "BPMN_XML",
            Self::JsonWorkflow => "JSON_WORKFLOW",
            Self::YamlWorkflow => "YAML_WORKFLOW",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::BpmnXml => "BPMN 2.0 XML",
            Self::JsonWorkflow => "JSON Workflow",
            Self::YamlWorkflow => "YAML Workflow",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DetectedFormat {
    pub kind: InputFormat,
    pub name: String,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedProcess {
    pub detected_format: String,
    pub format_name: String,
    pub source_name: String,
    pub title: String,
    pub participants: Vec<String>,
    pub pools_and_lanes: Vec<String>,
    pub tasks: Vec<ProcessElement>,
    pub events: Vec<ProcessElement>,
    pub gateways: Vec<ProcessElement>,
    pub flows: Vec<String>,
    pub message_flows: Vec<String>,
    pub data_objects: Vec<String>,
    pub raw_excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyserAgentConfig {
    pub name: String,
    pub instructions: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyserSettings {
    #[serde(default)]
    pub parallel_execution: bool,
    #[serde(default = "crate::analyser::agents::default_actor_agent")]
    pub actor_agent: AnalyserAgentConfig,
    #[serde(default = "crate::analyser::agents::default_structure_agent")]
    pub structure_agent: AnalyserAgentConfig,
    #[serde(default = "crate::analyser::agents::default_flow_agent")]
    pub flow_agent: AnalyserAgentConfig,
    #[serde(default = "crate::analyser::agents::default_data_agent")]
    pub data_agent: AnalyserAgentConfig,
    #[serde(default = "crate::analyser::agents::default_reporter_agent")]
    pub reporter_agent: AnalyserAgentConfig,
}

#[derive(Debug, Clone)]
pub struct AnalyserSettingsBundle {
    pub settings: AnalyserSettings,
    pub template_markdown: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentStatusEvent {
    pub agent: String,
    pub label: String,
    pub phase: String,
    pub status: String,
    pub cycle: u32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentOutputEvent {
    pub agent: String,
    pub label: String,
    pub phase: String,
    pub cycle: u32,
    pub chunk: String,
}

#[derive(Debug, Clone)]
pub struct AnalysisOutcome {
    pub markdown: String,
    pub model: simulator_domain::model::ProcessModel,
    pub detected_format: String,
    pub format_name: String,
    /// Token-counting (cost estimation): total input/output tokens summed
    /// across all analyser LLM agent stages. Both 0 when Ollama was unavailable.
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct TemplateSections {
    pub title: String,
    pub overview: String,
    pub participants: String,
    pub pools_and_lanes: String,
    pub tasks: String,
    pub events: String,
    pub gateways: String,
    pub flows: String,
    pub message_flows: String,
    pub data_objects: String,
    pub process_logic: String,
    pub summary: String,
}
