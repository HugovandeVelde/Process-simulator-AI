use anyhow::{anyhow, Result};

use crate::analyser::storage;
use crate::analyser::types::{AnalyserSettings, AnalyserSettingsBundle};
use crate::api_types::{AnalyserAgentConfigDto, AnalyserSettingsDto, UpdateAnalyserSettingsRequest};

fn dto_agent(agent: &AnalyserAgentConfigDto) -> crate::analyser::types::AnalyserAgentConfig {
    crate::analyser::types::AnalyserAgentConfig {
        name: agent.name.trim().to_string(),
        instructions: agent.instructions.trim().to_string(),
    }
}

fn dto_to_settings(dto: &UpdateAnalyserSettingsRequest) -> Result<AnalyserSettingsBundle> {
    if [
        &dto.actor_agent,
        &dto.structure_agent,
        &dto.flow_agent,
        &dto.data_agent,
        &dto.reporter_agent,
    ]
    .iter()
    .any(|agent| agent.name.trim().is_empty())
    {
        return Err(anyhow!("Agent names cannot be empty."));
    }
    if [
        &dto.actor_agent,
        &dto.structure_agent,
        &dto.flow_agent,
        &dto.data_agent,
        &dto.reporter_agent,
    ]
    .iter()
    .any(|agent| agent.instructions.trim().is_empty())
    {
        return Err(anyhow!("Agent instructions cannot be empty."));
    }

    Ok(AnalyserSettingsBundle {
        settings: AnalyserSettings {
            parallel_execution: dto.parallel_execution,
            actor_agent: dto_agent(&dto.actor_agent),
            structure_agent: dto_agent(&dto.structure_agent),
            flow_agent: dto_agent(&dto.flow_agent),
            data_agent: dto_agent(&dto.data_agent),
            reporter_agent: dto_agent(&dto.reporter_agent),
        },
        template_markdown: dto.template_markdown.clone(),
    })
}

fn settings_to_dto(bundle: AnalyserSettingsBundle) -> AnalyserSettingsDto {
    AnalyserSettingsDto {
        parallel_execution: bundle.settings.parallel_execution,
        actor_agent: AnalyserAgentConfigDto {
            name: bundle.settings.actor_agent.name,
            instructions: bundle.settings.actor_agent.instructions,
        },
        structure_agent: AnalyserAgentConfigDto {
            name: bundle.settings.structure_agent.name,
            instructions: bundle.settings.structure_agent.instructions,
        },
        flow_agent: AnalyserAgentConfigDto {
            name: bundle.settings.flow_agent.name,
            instructions: bundle.settings.flow_agent.instructions,
        },
        data_agent: AnalyserAgentConfigDto {
            name: bundle.settings.data_agent.name,
            instructions: bundle.settings.data_agent.instructions,
        },
        reporter_agent: AnalyserAgentConfigDto {
            name: bundle.settings.reporter_agent.name,
            instructions: bundle.settings.reporter_agent.instructions,
        },
        template_markdown: bundle.template_markdown,
    }
}

pub fn load_settings_dto() -> Result<AnalyserSettingsDto> {
    storage::load_bundle().map(settings_to_dto)
}

pub fn save_settings_dto(req: &UpdateAnalyserSettingsRequest) -> Result<AnalyserSettingsDto> {
    let bundle = dto_to_settings(req)?;
    storage::save_bundle(&bundle)?;
    Ok(settings_to_dto(bundle))
}

pub fn reset_settings_dto() -> Result<AnalyserSettingsDto> {
    storage::reset_defaults().map(settings_to_dto)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str, instructions: &str) -> AnalyserAgentConfigDto {
        AnalyserAgentConfigDto {
            name: name.to_string(),
            instructions: instructions.to_string(),
        }
    }

    #[test]
    fn dto_to_settings_requires_actor_and_data_agent_values() {
        let req = UpdateAnalyserSettingsRequest {
            parallel_execution: false,
            actor_agent: agent(" ", "Actor instructions"),
            structure_agent: agent("Structure", "Structure instructions"),
            flow_agent: agent("Flow", "Flow instructions"),
            data_agent: agent("Data", "Data instructions"),
            reporter_agent: agent("Reporter", "Reporter instructions"),
            template_markdown: "# Template".to_string(),
        };

        let error = dto_to_settings(&req).unwrap_err().to_string();
        assert!(error.contains("Agent names cannot be empty."));

        let req = UpdateAnalyserSettingsRequest {
            actor_agent: agent("Actors", "Actor instructions"),
            data_agent: agent("Data", " "),
            ..req
        };

        let error = dto_to_settings(&req).unwrap_err().to_string();
        assert!(error.contains("Agent instructions cannot be empty."));
    }
}
