mod capacity;
mod capacity_diagnostics;
mod capacity_repetitions;
mod common;
mod flamegraphs;
mod frame_metrics;
mod project_code;
mod render;
mod resource_budgets;
mod resource_contracts;
mod resource_diagnostics;
mod resources;
pub(crate) mod review;
mod search;
mod slowspots;
mod speed_report;
mod workflows;
pub use workflows::search_workflows;

pub use capacity::capacity_report;
pub use capacity::promise_capacity_report;
/// Where the run reads and writes Criterion output.
pub(crate) use common::criterion_dir;
pub use flamegraphs::flamegraphs;
pub use frame_metrics::frame_metrics;
pub use project_code::project_code_metrics;
pub use resources::promise_resource_profiles;
pub use resources::resource_profiles;
pub use review::{describe_promises, performance_review, validate_registry};
pub use search::search_speed;
pub use slowspots::slowspots;
pub use speed_report::speed_efficiency_report;

pub(crate) mod residency;

pub(crate) mod instructions;
