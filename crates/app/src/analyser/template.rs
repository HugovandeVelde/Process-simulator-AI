use anyhow::{anyhow, Result};

use crate::analyser::types::TemplateSections;

pub fn default_template() -> &'static str {
    r#"# {{title}}

## Overview
{{overview}}

## Participants
{{participants}}

### Pools / Lanes
{{pools_and_lanes}}

## Process Elements

### Tasks
{{tasks}}

### Events
{{events}}

### Gateways
{{gateways}}

## Sequence Flows
{{flows}}

## Message Flows
{{message_flows}}

## Data Objects
{{data_objects}}

## Process Logic
{{process_logic}}

## Summary
{{summary}}
"#
}

pub fn validate_template(template: &str) -> Result<()> {
    for key in [
        "{{title}}",
        "{{overview}}",
        "{{participants}}",
        "{{tasks}}",
        "{{process_logic}}",
        "{{summary}}",
    ] {
        if !template.contains(key) {
            return Err(anyhow!("Template is missing required placeholder {key}."));
        }
    }
    Ok(())
}

pub fn render_template(template: &str, sections: &TemplateSections) -> String {
    template
        .replace("{{title}}", &sections.title)
        .replace("{{overview}}", &sections.overview)
        .replace("{{participants}}", &sections.participants)
        .replace("{{pools_and_lanes}}", &sections.pools_and_lanes)
        .replace("{{tasks}}", &sections.tasks)
        .replace("{{events}}", &sections.events)
        .replace("{{gateways}}", &sections.gateways)
        .replace("{{flows}}", &sections.flows)
        .replace("{{message_flows}}", &sections.message_flows)
        .replace("{{data_objects}}", &sections.data_objects)
        .replace("{{process_logic}}", &sections.process_logic)
        .replace("{{summary}}", &sections.summary)
}

#[cfg(test)]
mod tests {
    use super::{default_template, render_template, validate_template};
    use crate::analyser::types::TemplateSections;

    #[test]
    fn default_template_is_valid() {
        assert!(validate_template(default_template()).is_ok());
    }

    #[test]
    fn validate_template_rejects_missing_required_placeholder() {
        // Missing {{summary}} → the error branch fires with a descriptive message.
        let incomplete = "# {{title}}\n{{overview}}\n{{participants}}\n{{tasks}}\n{{process_logic}}\n";
        let err = validate_template(incomplete).unwrap_err();
        assert!(err.to_string().contains("{{summary}}"));
    }

    #[test]
    fn render_template_replaces_tokens() {
        let rendered = render_template(
            default_template(),
            &TemplateSections {
                title: "Order".to_string(),
                overview: "Overview".to_string(),
                participants: "* Customer".to_string(),
                pools_and_lanes: "".to_string(),
                tasks: "* Task".to_string(),
                events: "".to_string(),
                gateways: "".to_string(),
                flows: "".to_string(),
                message_flows: "".to_string(),
                data_objects: "".to_string(),
                process_logic: "1. Start".to_string(),
                summary: "Done".to_string(),
            },
        );
        assert!(rendered.contains("# Order"));
        assert!(rendered.contains("## Overview\nOverview"));
    }
}
