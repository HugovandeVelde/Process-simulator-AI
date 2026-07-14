//! Pure text/markdown formatters for simulation output.
//!
//! These functions take `&SimulationOutput` and produce human-readable strings.
//! No I/O, no async, no infrastructure dependencies.

use crate::sim_io::{SimulationOutput, Verdict};

pub fn render_markdown(output: &SimulationOutput, display_limit: Option<usize>) -> String {
    let mut out = String::new();

    // Partial-results banner: when the run was stopped early, lead with how many
    // of the requested runs actually completed so the aggregate below is read in
    // context. `requested_runs == 0` (legacy/default values) falls back to the
    // completed count so the total never reads as zero.
    if output.was_cancelled {
        let completed = output.runs.len();
        let requested = if output.requested_runs == 0 {
            completed
        } else {
            output.requested_runs
        };
        out.push_str(&format!(
            "> ⏹ **Stopped after {completed}/{requested} runs — partial results.**\n\n"
        ));
    }

    out.push_str("## Simulation Runs\n\n");
    out.push_str("| Run # | Total Duration (min) | Issues | Limit Hits | Limit Delay (min) | Labor Cost | Task Cost | Total Cost | Bottleneck | Verdict |\n");
    out.push_str("| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- | :--- |\n");

    let total_runs = output.runs.len();
    let shown = display_limit
        .map(|n| n.min(total_runs))
        .unwrap_or(total_runs);

    for run in output.runs.iter().take(shown) {
        out.push_str(&format!(
            "| {} | {:.2} | {} | {} | {:.2} | {:.2} | {:.2} | {:.2} | {} | {} |\n",
            run.run_index,
            run.total_duration_min,
            run.issue_count,
            run.limitation_hits,
            run.limitation_delay_min,
            run.labor_cost,
            run.task_cost,
            run.total_cost,
            run.bottleneck_task,
            run.verdict.label(),
        ));
    }

    if shown < total_runs {
        out.push_str(&format!(
            "\n> Showing first {} of {} runs in UI; remaining runs are hidden from the live results panel.\n",
            shown, total_runs
        ));
    }

    out.push_str("\n---\n\n## Statistical Summary\n\n");
    out.push_str(&format!(
        "- Min total duration: **{:.2} min**\n",
        output.summary.min_duration_min
    ));
    out.push_str(&format!(
        "- Max total duration: **{:.2} min**\n",
        output.summary.max_duration_min
    ));
    out.push_str(&format!(
        "- Avg total duration: **{:.2} min**\n",
        output.summary.avg_duration_min
    ));
    out.push_str(&format!(
        "- Error-run rate: **{:.1}%**\n",
        output.summary.error_run_rate_pct
    ));
    out.push_str(&format!(
        "- Avg limitation delay: **{:.2} min**\n",
        output.summary.avg_limitation_delay_min
    ));
    out.push_str(&format!(
        "- Runs with active limitations: **{:.1}%**\n",
        output.summary.runs_with_limitations_pct
    ));

    let has_costs = output.summary.avg_total_cost > 0.0;
    if has_costs {
        out.push_str("\n### Cost Summary\n\n");
        out.push_str(&format!(
            "- Labor cost: min **{:.2}** / avg **{:.2}** / max **{:.2}**\n",
            output.summary.min_labor_cost,
            output.summary.avg_labor_cost,
            output.summary.max_labor_cost,
        ));
        out.push_str(&format!(
            "- Task cost: min **{:.2}** / avg **{:.2}** / max **{:.2}**\n",
            output.summary.min_task_cost,
            output.summary.avg_task_cost,
            output.summary.max_task_cost,
        ));
        out.push_str(&format!(
            "- Total cost: min **{:.2}** / avg **{:.2}** / max **{:.2}**\n",
            output.summary.min_total_cost,
            output.summary.avg_total_cost,
            output.summary.max_total_cost,
        ));
    }

    out.push_str("\n### Verdict Distribution\n\n");
    out.push_str("| Verdict | Count |\n");
    out.push_str("| :--- | ---: |\n");
    let smooth = output
        .summary
        .verdict_counts
        .get(&Verdict::Smooth)
        .copied()
        .unwrap_or(0);
    let minor = output
        .summary
        .verdict_counts
        .get(&Verdict::MinorIssues)
        .copied()
        .unwrap_or(0);
    let major = output
        .summary
        .verdict_counts
        .get(&Verdict::MajorIssues)
        .copied()
        .unwrap_or(0);
    out.push_str(&format!("| {} | {} |\n", Verdict::Smooth.label(), smooth));
    out.push_str(&format!(
        "| {} | {} |\n",
        Verdict::MinorIssues.label(),
        minor
    ));
    out.push_str(&format!(
        "| {} | {} |\n",
        Verdict::MajorIssues.label(),
        major
    ));

    render_bottleneck_frequency_section(output, &mut out);
    render_actor_impact_section(output, &mut out);
    render_phase_b_arrival_section(output, &mut out);
    render_agentic_decisions_section(output, &mut out);
    render_gateway_outcomes_section(output, &mut out);
    render_loop_iteration_section(output, &mut out);
    render_gateway_failures_section(output, &mut out);

    out
}

fn render_bottleneck_frequency_section(output: &SimulationOutput, out: &mut String) {
    out.push_str("\n### Bottleneck Frequency\n\n");
    out.push_str("| Task | Count |\n");
    out.push_str("| :--- | ---: |\n");

    let mut bottlenecks: Vec<(&String, &usize)> = output.summary.bottleneck_counts.iter().collect();
    bottlenecks.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    for (task, count) in bottlenecks {
        out.push_str(&format!("| {} | {} |\n", task, count));
    }
}

/// Actor-impact section: only emitted when there is queueing or resource utilization data.
fn render_actor_impact_section(output: &SimulationOutput, out: &mut String) {
    let has_actor_impact =
        output.summary.avg_queue_wait_min > 0.0 || !output.summary.resource_utilization.is_empty();
    if !has_actor_impact {
        return;
    }
    out.push_str("\n### Actor Impact\n\n");
    out.push_str(&format!(
        "- Avg queue wait: **{:.2} min**\n",
        output.summary.avg_queue_wait_min
    ));
    out.push_str(&format!(
        "- Runs with queueing: **{:.1}%**\n",
        output.summary.runs_with_queueing_pct
    ));

    if !output.summary.resource_utilization.is_empty() {
        out.push_str("\n| Resource | Utilization |\n");
        out.push_str("| :--- | ---: |\n");
        let mut resources: Vec<(&String, &f64)> =
            output.summary.resource_utilization.iter().collect();
        resources.sort_by(|a, b| a.0.cmp(b.0));
        for (resource, utilization) in resources {
            out.push_str(&format!("| {} | {:.1}% |\n", resource, utilization));
        }
    }
}

/// Phase B: render arrival-stream summary section. Only emitted when
/// `total_cases_completed_across_runs > 0` or `total_cases_still_in_flight_across_runs > 0`
/// (i.e., arrival streams were active). Skipped for single-case simulations.
fn render_phase_b_arrival_section(output: &SimulationOutput, out: &mut String) {
    let completed = output.summary.total_cases_completed_across_runs;
    let in_flight = output.summary.total_cases_still_in_flight_across_runs;
    if completed == 0 && in_flight == 0 {
        return;
    }
    out.push_str("\n### Arrival Stream Summary (Phase B)\n\n");
    out.push_str(&format!(
        "- Completed cases across all runs: **{}**\n",
        completed
    ));
    if in_flight > 0 {
        out.push_str(&format!(
            "- Cases still in-flight at window end: **{}** ⚠ (process may be overloaded)\n",
            in_flight
        ));
    }
    if let Some(avg) = output.summary.avg_case_cycle_time_min {
        out.push_str(&format!(
            "- Avg case cycle time: **{:.2} min**\n",
            avg
        ));
    }
    if let (Some(mn), Some(mx)) = (output.summary.min_case_cycle_time_min, output.summary.max_case_cycle_time_min) {
        out.push_str(&format!(
            "- Case cycle time range: **{:.2}** – **{:.2} min**\n",
            mn, mx
        ));
    }
    if let Some(p95) = output.summary.p95_case_cycle_time_min {
        out.push_str(&format!(
            "- p95 case cycle time: **{:.2} min**\n",
            p95
        ));
    }
}

/// Render `rate` ∈ [0.0, 1.0] as a fixed-width bar of solid + empty blocks.
/// Uses `▮` for filled and `▯` for empty.
pub fn ascii_bar(rate: f64, width: usize) -> String {
    let clamped = rate.clamp(0.0, 1.0);
    let filled = (clamped * width as f64).round() as usize;
    let mut s = String::with_capacity(width);
    for _ in 0..filled {
        s.push('▮');
    }
    for _ in filled..width {
        s.push('▯');
    }
    s
}

fn render_gateway_outcomes_section(output: &SimulationOutput, out: &mut String) {
    if output.summary.gateway_branch_rates.is_empty() {
        return;
    }
    out.push_str("\n## Gateway outcomes\n\n");
    let mut gateway_ids: Vec<&String> = output.summary.gateway_branch_rates.keys().collect();
    gateway_ids.sort();
    for gid in gateway_ids {
        let rates = &output.summary.gateway_branch_rates[gid];
        out.push_str(&format!("### {gid}\n\n"));
        out.push_str("| Edge | Distribution | Take rate |\n|---|---|---|\n");
        let mut edge_ids: Vec<&String> = rates.keys().collect();
        edge_ids.sort();
        for eid in edge_ids {
            let rate = rates[eid];
            out.push_str(&format!(
                "| {eid} | {} | {:.1}% |\n",
                ascii_bar(rate, 10),
                rate * 100.0
            ));
        }
        out.push_str("\n");
    }
}

fn render_loop_iteration_section(output: &SimulationOutput, out: &mut String) {
    if output.summary.gateway_iteration_stats.is_empty() {
        return;
    }
    out.push_str("\n## Loop iteration summary\n\n");
    out.push_str("| Gateway | Min | p50 | Mean | p95 | Max |\n|---|---|---|---|---|---|\n");
    let mut keys: Vec<&String> = output.summary.gateway_iteration_stats.keys().collect();
    keys.sort();
    for gid in keys {
        let s = &output.summary.gateway_iteration_stats[gid];
        out.push_str(&format!(
            "| {gid} | {:.0} | {:.1} | {:.2} | {:.1} | {:.0} |\n",
            s.min, s.p50, s.mean, s.p95, s.max
        ));
    }
    out.push('\n');
}

fn pretty_failure_reason(key: &str) -> &'static str {
    match key {
        "cap_hit" => "Cap-hit (loop max iterations exceeded)",
        "deadlock" => "Deadlock (parallel-join missing token)",
        "unescapable_loop" => "Unescapable loop",
        _ => "Other",
    }
}

fn render_gateway_failures_section(output: &SimulationOutput, out: &mut String) {
    if output.summary.gateway_failure_run_rate_pct <= 0.0 {
        return;
    }
    out.push_str(&format!(
        "\n## Gateway failures\n\n⚠ {:.1}% of runs failed at a gateway.\n\n",
        output.summary.gateway_failure_run_rate_pct
    ));
    let mut keys: Vec<&String> = output.summary.gateway_failures_by_reason.keys().collect();
    keys.sort();
    for reason in keys {
        let count = output.summary.gateway_failures_by_reason[reason];
        let label = pretty_failure_reason(reason);
        out.push_str(&format!("- {label}: {count} runs\n"));
    }
}

/// Appends the "Agentic Decisions" section to the markdown output iff
/// `agentic_decisions` is present. Separated from `render_markdown` to keep
/// cognitive complexity low.
fn render_agentic_decisions_section(output: &SimulationOutput, out: &mut String) {
    let Some(ref decisions) = output.agentic_decisions else {
        return;
    };

    out.push_str("\n---\n\n## Agentic Decisions\n\n");

    if decisions.fallback_to_role_eligibility {
        out.push_str(
            "> **Note:** Agentic skill-match running in fallback mode — Ollama unavailable. \
            Skill scores reflect binary role-name eligibility only.\n\n",
        );
    } else {
        out.push_str(
            "> **Note:** Skill-match scores reflect language similarity between actor and \
            task names inferred via embeddings — not verified domain expertise.\n\n",
        );
    }

    out.push_str(&format!(
        "- Utilization variance: **{:.4}**\n",
        decisions.utilization_variance
    ));
    out.push_str(&format!(
        "- Avg skill-match score: **{:.4}**\n",
        decisions.skill_match_score_avg
    ));
    out.push_str(&format!(
        "- Peer-pull events (load-balance triggers): **{}**\n",
        decisions.peer_pull_events
    ));
    out.push_str(&format!(
        "- Fallback to role eligibility: **{}**\n",
        decisions.fallback_to_role_eligibility
    ));

    if !decisions.per_actor.is_empty() {
        out.push_str("\n### Per-Actor Averages Per Run\n\n");
        out.push_str("| Actor | Avg Tasks Completed | Avg Skill Score | Avg Idle (s) | Avg Pulled From Peers |\n");
        out.push_str("| :--- | ---: | ---: | ---: | ---: |\n");
        for trace in &decisions.per_actor {
            out.push_str(&format!(
                "| {} | {:.2} | {:.4} | {:.2} | {:.2} |\n",
                trace.actor_name,
                trace.avg_tasks_completed,
                trace.avg_skill_match_score,
                trace.avg_idle_seconds,
                trace.avg_pulled_from_peers,
            ));
        }
    }
}

pub fn render_detailed_txt(output: &SimulationOutput) -> String {
    let total_runs = output.runs.len();
    let detail_runs: Vec<&crate::sim_io::RunResult> = output
        .runs
        .iter()
        .filter(|r| !r.task_details.is_empty())
        .collect();
    let shown = detail_runs.len();

    let mut out = String::new();
    out.push_str("Process Simulation — Step-by-Step Run Details\n");
    out.push_str(&format!("Total Runs: {total_runs}"));
    if shown < total_runs {
        out.push_str(&format!(" (details captured for first {shown})"));
    }
    out.push('\n');
    out.push_str(&"=".repeat(70));
    out.push('\n');

    for run in &detail_runs {
        out.push('\n');
        out.push_str(&format!(
            "=== Run {} (Total: {:.2} min | Bottleneck: {} | Verdict: {}) ===\n",
            run.run_index,
            run.total_duration_min,
            run.bottleneck_task,
            run.verdict.label(),
        ));

        // Determine column widths.
        let name_width = run
            .task_details
            .iter()
            .map(|d| d.task_name.len())
            .max()
            .unwrap_or(4)
            .max(4);
        let res_width = run
            .task_details
            .iter()
            .filter_map(|d| d.resource_name.as_ref().map(|r| r.len()))
            .max()
            .unwrap_or(8)
            .max(8);

        out.push_str(&format!(
            "{:<nw$} | {:>rw$} | {:>11} | {:>14} | {:>11} | {:>6} | {:>11} | {:>10} | {:>10} | {:>9} | {:>10}\n",
            "Task",
            "Resource",
            "Start (min)",
            "Duration (min)",
            "Finish (min)",
            "Issues",
            "Limit Delay",
            "Queue Wait",
            "Labor Cost",
            "Task Cost",
            "Total Cost",
            nw = name_width,
            rw = res_width,
        ));
        out.push_str(&format!(
            "{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {}\n",
            "-".repeat(name_width),
            "-".repeat(res_width),
            "-".repeat(11),
            "-".repeat(14),
            "-".repeat(11),
            "-".repeat(6),
            "-".repeat(11),
            "-".repeat(10),
            "-".repeat(10),
            "-".repeat(9),
            "-".repeat(10),
        ));

        for detail in &run.task_details {
            let duration_col = if detail.skipped {
                "(skipped)".to_string()
            } else {
                format!("{:.2}", detail.duration_min)
            };
            let resource_col = detail.resource_name.as_deref().unwrap_or("-");
            out.push_str(&format!(
                "{:<nw$} | {:>rw$} | {:>11.2} | {:>14} | {:>11.2} | {:>6} | {:>11.2} | {:>10.2} | {:>10.2} | {:>9.2} | {:>10.2}\n",
                detail.task_name,
                resource_col,
                detail.start_min,
                duration_col,
                detail.finish_min,
                detail.issue_hits,
                detail.limitation_delay_min,
                detail.queue_wait_min,
                detail.labor_cost,
                detail.task_cost,
                detail.labor_cost + detail.task_cost,
                nw = name_width,
                rw = res_width,
            ));
        }

        out.push_str(&format!(
            "\n  Run totals — Labor: {:.2} | Task: {:.2} | Total: {:.2}\n",
            run.labor_cost, run.task_cost, run.total_cost,
        ));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim_io::{
        AgenticActorTrace, AgenticDecisions, RunResult, SimulationOutput, SummaryResult,
        TaskRunDetail,
    };

    fn task_detail(name: &str, skipped: bool, resource: Option<&str>) -> TaskRunDetail {
        TaskRunDetail {
            task_name: name.to_string(),
            start_min: 0.0,
            duration_min: 3.5,
            finish_min: 3.5,
            issue_hits: 0,
            limitation_delay_min: 0.0,
            skipped,
            resource_name: resource.map(|r| r.to_string()),
            queue_wait_min: 0.0,
            labor_cost: 1.0,
            task_cost: 2.0,
            loop_iteration: 1,
            case_id: None,
            total_shift_wait_min: 0.0,
            queue_jump_count: 0,
            graph_node_id: None,
        }
    }

    #[test]
    fn render_markdown_emits_cost_actor_and_arrival_sections() {
        let summary = SummaryResult {
            avg_total_cost: 100.0, // triggers Cost Summary
            avg_queue_wait_min: 5.0, // triggers Actor Impact
            runs_with_queueing_pct: 50.0,
            resource_utilization: [("Oven".to_string(), 73.5)].into_iter().collect(),
            total_cases_completed_across_runs: 10, // triggers Arrival Stream Summary
            total_cases_still_in_flight_across_runs: 2,
            avg_case_cycle_time_min: Some(12.0),
            min_case_cycle_time_min: Some(8.0),
            max_case_cycle_time_min: Some(20.0),
            p95_case_cycle_time_min: Some(19.0),
            ..Default::default()
        };
        let output = SimulationOutput {
            runs: vec![RunResult::default()],
            summary,
            agentic_decisions: None,
            ..Default::default()
        };
        let md = render_markdown(&output, None);
        assert!(md.contains("### Cost Summary"));
        assert!(md.contains("### Actor Impact"));
        assert!(md.contains("| Oven | 73.5% |"));
        assert!(md.contains("Arrival Stream Summary"));
        assert!(md.contains("still in-flight"));
        assert!(md.contains("Avg case cycle time"));
        assert!(md.contains("p95 case cycle time"));
    }

    #[test]
    fn render_markdown_shows_partial_banner_only_when_cancelled() {
        // Not cancelled → no banner.
        let normal = SimulationOutput {
            runs: vec![RunResult::default(), RunResult::default()],
            requested_runs: 2,
            was_cancelled: false,
            ..Default::default()
        };
        assert!(!render_markdown(&normal, None).contains("Stopped after"));

        // Cancelled after 2 of 5 → banner with the completed/requested counts.
        let cancelled = SimulationOutput {
            runs: vec![RunResult::default(), RunResult::default()],
            requested_runs: 5,
            was_cancelled: true,
            ..Default::default()
        };
        let md = render_markdown(&cancelled, None);
        assert!(md.contains("Stopped after 2/5 runs"), "got: {md}");
    }

    #[test]
    fn render_markdown_emits_agentic_section_with_per_actor_table() {
        let decisions = AgenticDecisions {
            utilization_variance: 0.1234,
            skill_match_score_avg: 0.5,
            peer_pull_events: 3,
            fallback_to_role_eligibility: false, // exercises the "embeddings" note
            per_actor: vec![AgenticActorTrace {
                actor_name: "Alice".to_string(),
                avg_tasks_completed: 4.0,
                avg_skill_match_score: 0.8,
                avg_idle_seconds: 12.0,
                avg_pulled_from_peers: 1.0,
            }],
            ..Default::default()
        };
        let output = SimulationOutput {
            runs: vec![RunResult::default()],
            summary: SummaryResult::default(),
            agentic_decisions: Some(decisions),
            ..Default::default()
        };
        let md = render_markdown(&output, None);
        assert!(md.contains("## Agentic Decisions"));
        assert!(md.contains("language similarity")); // non-fallback note
        assert!(md.contains("### Per-Actor Averages Per Run"));
        assert!(md.contains("| Alice |"));
    }

    #[test]
    fn render_markdown_agentic_fallback_note_when_ollama_unavailable() {
        let decisions = AgenticDecisions {
            fallback_to_role_eligibility: true, // exercises the fallback note branch
            ..Default::default()
        };
        let output = SimulationOutput {
            runs: vec![],
            summary: SummaryResult::default(),
            agentic_decisions: Some(decisions),
            ..Default::default()
        };
        let md = render_markdown(&output, None);
        assert!(md.contains("fallback mode — Ollama unavailable"));
    }

    #[test]
    fn render_detailed_txt_handles_skipped_and_missing_resource() {
        let run = RunResult {
            run_index: 1,
            total_duration_min: 7.0,
            bottleneck_task: "Bake".to_string(),
            task_details: vec![
                task_detail("Prep", false, Some("Chef")),
                task_detail("Wait", true, None), // skipped + no resource column
            ],
            labor_cost: 2.0,
            task_cost: 4.0,
            total_cost: 6.0,
            ..Default::default()
        };
        let output = SimulationOutput {
            runs: vec![run],
            summary: SummaryResult::default(),
            agentic_decisions: None,
            ..Default::default()
        };
        let txt = render_detailed_txt(&output);
        assert!(txt.contains("=== Run 1"));
        assert!(txt.contains("(skipped)"));
        assert!(txt.contains("Chef"));
        assert!(txt.contains("Run totals"));
    }

    #[test]
    fn pretty_failure_reason_maps_known_keys_and_defaults() {
        assert_eq!(pretty_failure_reason("cap_hit"), "Cap-hit (loop max iterations exceeded)");
        assert_eq!(pretty_failure_reason("deadlock"), "Deadlock (parallel-join missing token)");
        assert_eq!(pretty_failure_reason("unescapable_loop"), "Unescapable loop");
        assert_eq!(pretty_failure_reason("anything_else"), "Other");
    }

    #[test]
    fn ascii_bar_clamps_and_fills_proportionally() {
        assert_eq!(ascii_bar(0.0, 4), "▯▯▯▯");
        assert_eq!(ascii_bar(1.0, 4), "▮▮▮▮");
        assert_eq!(ascii_bar(0.5, 4), "▮▮▯▯");
        // Out-of-range values are clamped.
        assert_eq!(ascii_bar(5.0, 3), "▮▮▮");
        assert_eq!(ascii_bar(-1.0, 3), "▯▯▯");
    }
}
