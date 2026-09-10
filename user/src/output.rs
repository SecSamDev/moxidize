use std::io::Write;

use handlebars::Handlebars;
use moxidize_core::{api::ReportData, err::MoxidizeResult};

pub fn result_to_string(r: MoxidizeResult<()>) -> String {
    match r {
        Ok(_) => "OK".into(),
        Err(e) => format!("ERR: {}", e),
    }
}

pub fn persist_report(id: &str, report: &str) -> Result<String, String> {
    let file_name = format!("report-{}.md", id);
    let mut file = std::fs::File::create(&file_name)
        .map_err(|e| format!("cannot create report file: {e}"))?;
    file.write_all(report.as_bytes())
        .map_err(|e| format!("cannot write report file: {e}"))?;
    Ok(file_name)
}

pub fn persist_report_json(id: &str, data: &ReportData) -> Result<String, String> {
    let file_name = format!("report-{}.json", id);
    let json = serde_json::to_string_pretty(data)
        .map_err(|e| format!("cannot serialize report: {e}"))?;
    let mut file = std::fs::File::create(&file_name)
        .map_err(|e| format!("cannot create report file: {e}"))?;
    file.write_all(json.as_bytes())
        .map_err(|e| format!("cannot write report file: {e}"))?;
    Ok(file_name)
}

/// Render report data using a Handlebars template file and save it.
/// Looks for a template at:
///   1. `template_path` if provided
///   2. `~/.moxidize/templates/report.hbs` if it exists
///   3. The built-in default template
pub fn persist_report_with_template(
    id: &str,
    data: &ReportData,
    template_path: Option<&str>,
) -> Result<String, String> {
    let template_src = load_template(template_path)?;
    let mut hbs = Handlebars::new();
    hbs.register_template_string("report", &template_src)
        .map_err(|e| format!("invalid template: {e}"))?;
    let rendered = hbs
        .render("report", data)
        .map_err(|e| format!("template render error: {e}"))?;

    let ext = if template_path
        .map(|p| p.ends_with(".json"))
        .unwrap_or(false)
    {
        "json"
    } else {
        "md"
    };
    let file_name = format!("report-{}.{}", id, ext);
    let mut file = std::fs::File::create(&file_name)
        .map_err(|e| format!("cannot create report file: {e}"))?;
    file.write_all(rendered.as_bytes())
        .map_err(|e| format!("cannot write report file: {e}"))?;
    Ok(file_name)
}

fn load_template(explicit_path: Option<&str>) -> Result<String, String> {
    // 1. Explicit path
    if let Some(path) = explicit_path {
        return std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read template '{}': {e}", path));
    }

    // 2. User global default
    if let Some(home) = dirs_path() {
        let default_path = home.join(".moxidize").join("templates").join("report.hbs");
        if default_path.exists() {
            return std::fs::read_to_string(&default_path)
                .map_err(|e| format!("cannot read template '{}': {e}", default_path.display()));
        }
    }

    // 3. Built-in default
    Ok(DEFAULT_TEMPLATE.to_string())
}

fn dirs_path() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(std::path::PathBuf::from)
}

const DEFAULT_TEMPLATE: &str = r#"# {{scenario_name}}

**Status:** {{status}}  **Agents:** {{passed_agents}}/{{total_agents}}

{{#each scenes}}
## {{name}}

| ID | State | Action | Agent | Hostname | Duration | Error |
|----|-------|--------|-------|----------|----------|-------|
{{#each tasks}}{{#each results}}| {{../id}} | {{status}} | {{../action}} | {{agent}} | {{hostname}} | {{#if duration_ms}}{{duration_ms}}ms{{/if}} | {{#if error}}{{error}}{{/if}} |
{{/each}}{{/each}}
**Scene result:** {{passed}}/{{total}}

{{/each}}"#;

#[cfg(test)]
mod tests {
    use super::*;
    use moxidize_core::err::MoxidizeError;

    #[test]
    fn should_format_ok_result_as_ok() {
        assert_eq!(result_to_string(Ok(())), "OK");
    }

    #[test]
    fn should_format_err_result_with_err_prefix() {
        let result = result_to_string(Err(MoxidizeError::Other("boom".to_string())));
        assert!(result.starts_with("ERR: "));
    }
}
