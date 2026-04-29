use std::io::Write;

use moxidize_core::err::MoxidizeResult;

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
