//! Regression test for the `serde(alias = "edge_id")` backward-compatibility
//! shim on `BranchParam.branch_id` and the `alias = "edge_label"` shim on
//! `BranchParam.branch_label`.
//!
//! These aliases must be preserved as long as saved sessions on disk or active
//! LLM prompts may produce the old `edge_id` / `edge_label` field names.

use simulator_domain::parameter_set::parse_parameter_set;

#[test]
fn parses_legacy_edge_id_alias_into_branch_id() {
    // Construct a minimal ParameterSet JSON using the old `edge_id` field name.
    // `parse_parameter_set` takes a &str.
    let json = r#"{
        "actors": [],
        "tasks": [],
        "gateways": [
            {
                "gateway_id": "G1",
                "gateway_name": "Decide",
                "kind": "exclusive",
                "branches": [
                    {
                        "edge_id": "E_yes",
                        "edge_label": "Yes",
                        "target_node_id": "T_yes",
                        "probability": 0.7,
                        "is_loop_back": false
                    },
                    {
                        "edge_id": "E_no",
                        "edge_label": "No",
                        "target_node_id": "T_no",
                        "probability": 0.3,
                        "is_loop_back": false
                    }
                ],
                "max_iterations": null
            }
        ]
    }"#;

    let parsed = parse_parameter_set(json).expect("legacy alias must parse");
    let gw = parsed.gateways.iter().find(|g| g.gateway_id == "G1")
        .expect("G1 gateway must be present");

    assert_eq!(gw.branches.len(), 2, "should have 2 branches");
    assert!(
        gw.branches.iter().any(|b| b.branch_id == "E_yes"),
        "branch_id 'E_yes' must be populated from legacy 'edge_id' field"
    );
    assert!(
        gw.branches.iter().any(|b| b.branch_id == "E_no"),
        "branch_id 'E_no' must be populated from legacy 'edge_id' field"
    );
    assert!(
        gw.branches.iter().any(|b| b.branch_label.as_deref() == Some("Yes")),
        "branch_label 'Yes' must be populated from legacy 'edge_label' field"
    );
}
