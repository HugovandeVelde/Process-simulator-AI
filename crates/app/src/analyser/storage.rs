use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::analyser::agents::default_settings;
use crate::analyser::template::{default_template, validate_template};
use crate::analyser::types::{AnalyserSettings, AnalyserSettingsBundle};

const ANALYSER_DIR: &str = "analyser";
const SETTINGS_PATH: &str = "analyser/settings.json";
const TEMPLATE_PATH: &str = "analyser/template.md";

fn ensure_dir() -> Result<PathBuf> {
    let dir = PathBuf::from(ANALYSER_DIR);
    if !dir.exists() {
        fs::create_dir_all(&dir)
            .with_context(|| format!("Failed to create analyser config dir {}", dir.display()))?;
    }
    Ok(dir)
}

fn write_if_missing(path: &Path, contents: &str) -> Result<()> {
    if !path.exists() {
        fs::write(path, contents)
            .with_context(|| format!("Failed to initialize {}", path.display()))?;
    }
    Ok(())
}

pub fn ensure_defaults_exist() -> Result<()> {
    ensure_dir()?;
    let settings_path = PathBuf::from(SETTINGS_PATH);
    let template_path = PathBuf::from(TEMPLATE_PATH);
    write_if_missing(
        &settings_path,
        &serde_json::to_string_pretty(&default_settings())
            .context("Failed to serialize default analyser settings")?,
    )?;
    write_if_missing(&template_path, default_template())?;
    Ok(())
}

pub fn load_bundle() -> Result<AnalyserSettingsBundle> {
    ensure_defaults_exist()?;
    let settings_raw = fs::read_to_string(SETTINGS_PATH)
        .with_context(|| format!("Failed to read {SETTINGS_PATH}"))?;
    let template_raw = fs::read_to_string(TEMPLATE_PATH)
        .with_context(|| format!("Failed to read {TEMPLATE_PATH}"))?;

    let settings: AnalyserSettings = serde_json::from_str(&settings_raw)
        .with_context(|| format!("Failed to parse {SETTINGS_PATH}"))?;
    validate_template(&template_raw)?;

    Ok(AnalyserSettingsBundle {
        settings,
        template_markdown: template_raw,
    })
}

pub fn save_bundle(bundle: &AnalyserSettingsBundle) -> Result<()> {
    ensure_dir()?;
    validate_template(&bundle.template_markdown)?;
    fs::write(
        SETTINGS_PATH,
        serde_json::to_string_pretty(&bundle.settings)
            .context("Failed to serialize analyser settings")?,
    )
    .with_context(|| format!("Failed to write {SETTINGS_PATH}"))?;
    fs::write(TEMPLATE_PATH, &bundle.template_markdown)
        .with_context(|| format!("Failed to write {TEMPLATE_PATH}"))?;
    Ok(())
}

pub fn reset_defaults() -> Result<AnalyserSettingsBundle> {
    let bundle = AnalyserSettingsBundle {
        settings: default_settings(),
        template_markdown: default_template().to_string(),
    };
    save_bundle(&bundle)?;
    Ok(bundle)
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::sync::{Mutex, OnceLock};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn cwd_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn unique_temp_dir() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        env::temp_dir().join(format!("process-simulator-analyser-test-{nanos}"))
    }

    #[test]
    fn load_bundle_defaults_missing_actor_and_data_agents() {
        let _guard = cwd_lock().lock().expect("cwd lock poisoned");
        let temp_dir = unique_temp_dir();
        fs::create_dir_all(temp_dir.join(ANALYSER_DIR)).expect("temp analyser dir should be created");
        fs::write(
            temp_dir.join(SETTINGS_PATH),
            r#"{
  "parallel_execution": false,
  "parser_agent": {
    "name": "Parser",
    "instructions": "Legacy parser instructions"
  },
  "structure_agent": {
    "name": "Structure",
    "instructions": "Structure instructions"
  },
  "flow_agent": {
    "name": "Flow",
    "instructions": "Flow instructions"
  },
  "reporter_agent": {
    "name": "Reporter",
    "instructions": "Reporter instructions"
  }
}"#,
        )
        .expect("legacy settings should be written");
        fs::write(temp_dir.join(TEMPLATE_PATH), default_template()).expect("template should be written");

        let original_dir = env::current_dir().expect("current dir should be readable");
        env::set_current_dir(&temp_dir).expect("current dir should switch to temp dir");
        let bundle = load_bundle().expect("legacy settings should load");
        env::set_current_dir(original_dir).expect("current dir should be restored");
        fs::remove_dir_all(&temp_dir).expect("temp dir should be removed");

        assert_eq!(bundle.settings.actor_agent.name, "ActorRoleExtractor");
        assert!(!bundle.settings.actor_agent.instructions.trim().is_empty());
        assert_eq!(bundle.settings.data_agent.name, "DataAnalyst");
        assert!(!bundle.settings.data_agent.instructions.trim().is_empty());
    }

    #[test]
    fn save_and_load_bundle_preserves_actor_and_data_agents() {
        let _guard = cwd_lock().lock().expect("cwd lock poisoned");
        let temp_dir = unique_temp_dir();
        fs::create_dir_all(&temp_dir).expect("temp dir should be created");

        let bundle = AnalyserSettingsBundle {
            settings: AnalyserSettings {
                parallel_execution: true,
                actor_agent: crate::analyser::types::AnalyserAgentConfig {
                    name: "Custom Actors".to_string(),
                    instructions: "Custom actor instructions".to_string(),
                },
                structure_agent: crate::analyser::types::AnalyserAgentConfig {
                    name: "Structure".to_string(),
                    instructions: "Structure instructions".to_string(),
                },
                flow_agent: crate::analyser::types::AnalyserAgentConfig {
                    name: "Flow".to_string(),
                    instructions: "Flow instructions".to_string(),
                },
                data_agent: crate::analyser::types::AnalyserAgentConfig {
                    name: "Data".to_string(),
                    instructions: "Data instructions".to_string(),
                },
                reporter_agent: crate::analyser::types::AnalyserAgentConfig {
                    name: "Reporter".to_string(),
                    instructions: "Reporter instructions".to_string(),
                },
            },
            template_markdown: default_template().to_string(),
        };

        let original_dir = env::current_dir().expect("current dir should be readable");
        env::set_current_dir(&temp_dir).expect("current dir should switch to temp dir");
        save_bundle(&bundle).expect("bundle should save");
        let loaded = load_bundle().expect("bundle should reload");
        env::set_current_dir(original_dir).expect("current dir should be restored");
        fs::remove_dir_all(&temp_dir).expect("temp dir should be removed");

        assert_eq!(loaded.settings.actor_agent.name, "Custom Actors");
        assert_eq!(
            loaded.settings.actor_agent.instructions,
            "Custom actor instructions"
        );
        assert_eq!(loaded.settings.data_agent.name, "Data");
        assert_eq!(loaded.settings.data_agent.instructions, "Data instructions");
        assert!(loaded.settings.parallel_execution);
    }
}
