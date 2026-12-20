pub mod capacity_report;
pub mod measure_run;
pub mod partial_outcomes;
pub mod performance_review;
pub mod selection_plan;

use anyhow::Result;
use serde_json::json;
use std::path::Path;

pub(crate) fn export_schemas(output: &Path) -> Result<()> {
    std::fs::create_dir_all(output)?;
    let schemas = [
        (
            "residency_ladder",
            "residency_ladder.schema.json",
            "residency_ladder.json",
            serde_json::to_value(schemars::schema_for!(crate::residency::LadderArtifact))?,
        ),
        (
            "residency_trial",
            "residency_trial.schema.json",
            "residency trial input",
            serde_json::to_value(schemars::schema_for!(crate::residency::Trial))?,
        ),
        (
            "outcome",
            "outcome.schema.json",
            "manifest outcome",
            serde_json::to_value(schemars::schema_for!(crate::outcomes::Outcome))?,
        ),
        (
            performance_review::SCHEMA_ID,
            performance_review::SCHEMA_FILE,
            "performance_review.json",
            serde_json::to_value(schemars::schema_for!(
                performance_review::PerformanceReviewArtifact
            ))?,
        ),
        (
            measure_run::SCHEMA_ID,
            measure_run::SCHEMA_FILE,
            "measure_run.json",
            serde_json::to_value(schemars::schema_for!(measure_run::MeasureRunArtifact))?,
        ),
        (
            capacity_report::SCHEMA_ID,
            capacity_report::SCHEMA_FILE,
            "capacity_report.json",
            serde_json::to_value(schemars::schema_for!(
                capacity_report::CapacityReportArtifact
            ))?,
        ),
        (
            partial_outcomes::SCHEMA_ID,
            partial_outcomes::SCHEMA_FILE,
            "runs/<run-id>/partial-outcomes.json",
            serde_json::to_value(schemars::schema_for!(partial_outcomes::PartialOutcomes))?,
        ),
        (
            selection_plan::SCHEMA_ID,
            selection_plan::SCHEMA_FILE,
            "splens plan --json; measure_run.json selection",
            serde_json::to_value(schemars::schema_for!(selection_plan::SelectionPlan))?,
        ),
    ];
    for (_, file, _, schema) in &schemas {
        std::fs::write(
            output.join(file),
            format!("{}\n", serde_json::to_string_pretty(schema)?),
        )?;
    }
    let index = json!({"version": 1, "schemas": schemas.iter().map(|(id, file, artifact, _)| json!({
        "id": id, "file": file, "artifact": artifact,
    })).collect::<Vec<_>>()});
    std::fs::write(
        output.join("index.json"),
        format!("{}\n", serde_json::to_string_pretty(&index)?),
    )?;
    println!("Wrote schemas to {}", output.display());
    Ok(())
}
