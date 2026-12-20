pub mod ab_comparison;
pub mod capacity_report;
pub mod factor_failures;
pub mod fast_screen;
pub mod frame_cases;
pub mod measure_run;
pub mod partial_outcomes;
pub mod performance_review;
pub mod selection_plan;

use anyhow::Result;
use serde_json::json;
use std::path::Path;

/// The JSON schema of `T`.
fn schema<T: schemars::JsonSchema>() -> serde_json::Value {
    json!(schemars::schema_for!(T))
}

pub(crate) fn export_schemas(output: &Path) -> Result<()> {
    std::fs::create_dir_all(output)?;
    let schemas = [
        (
            "residency_ladder",
            "residency_ladder.schema.json",
            "residency_ladder.json",
            schema::<crate::residency::LadderArtifact>(),
        ),
        (
            "residency_trial",
            "residency_trial.schema.json",
            "residency trial input",
            schema::<crate::residency::Trial>(),
        ),
        (
            "outcome",
            "outcome.schema.json",
            "manifest outcome",
            schema::<crate::outcomes::Outcome>(),
        ),
        (
            performance_review::SCHEMA_ID,
            performance_review::SCHEMA_FILE,
            "performance_review.json",
            schema::<performance_review::PerformanceReviewArtifact>(),
        ),
        (
            measure_run::SCHEMA_ID,
            measure_run::SCHEMA_FILE,
            "measure_run.json",
            schema::<measure_run::MeasureRunArtifact>(),
        ),
        (
            capacity_report::SCHEMA_ID,
            capacity_report::SCHEMA_FILE,
            "capacity_report.json",
            schema::<capacity_report::CapacityReportArtifact>(),
        ),
        (
            partial_outcomes::SCHEMA_ID,
            partial_outcomes::SCHEMA_FILE,
            "runs/<run-id>/partial-outcomes.json",
            schema::<partial_outcomes::PartialOutcomes>(),
        ),
        (
            frame_cases::SCHEMA_ID,
            frame_cases::SCHEMA_FILE,
            "frame_cases.json (splens measure frames)",
            schema::<frame_cases::FrameCasesArtifact>(),
        ),
        (
            ab_comparison::SCHEMA_ID,
            ab_comparison::SCHEMA_FILE,
            "runs/<run-id>/ab_comparison.json (splens ab)",
            schema::<ab_comparison::AbComparisonArtifact>(),
        ),
        (
            fast_screen::SCHEMA_ID,
            fast_screen::SCHEMA_FILE,
            "runs/<run-id>/fast-screen.json (--fast)",
            schema::<fast_screen::FastScreen>(),
        ),
        (
            selection_plan::SCHEMA_ID,
            selection_plan::SCHEMA_FILE,
            "splens plan --json; measure_run.json selection",
            schema::<selection_plan::SelectionPlan>(),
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
