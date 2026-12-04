use ai_agent_stack_api::workflow_validation::{execution_layers, validate};
use serde_json::json;

fn graph(start: &str, end: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut nodes = vec![json!({"id": start, "type": "start", "config": {}})];
    if let Some(extra) = extra.as_array() {
        nodes.extend(extra.clone());
    }
    nodes.push(json!({"id": end, "type": "end", "config": {}}));
    json!({
        "nodes": nodes,
        "edges": [{"source": start, "target": end}]
    })
}

#[test]
fn accepts_a_minimal_graph_and_computes_layers() {
    let value = graph("start", "end", json!([]));
    let graph = validate(&value).unwrap();
    let layers = execution_layers(&graph);
    assert_eq!(
        layers,
        vec![vec!["start".to_string()], vec!["end".to_string()]]
    );
}

#[test]
fn rejects_duplicate_ids_and_cycles() {
    let duplicate = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "start", "type": "end", "config": {}}
        ],
        "edges": []
    });
    assert!(validate(&duplicate).unwrap_err().contains("Duplicate"));

    let cycle = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "a", "type": "approval", "config": {}},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [
            {"source": "start", "target": "a"},
            {"source": "a", "target": "a"}
        ]
    });
    assert!(validate(&cycle).unwrap_err().contains("Self edges"));
}

#[test]
fn rejects_credentials_and_bad_ui_positions() {
    let credential = graph(
        "start",
        "end",
        json!([{"id": "llm", "type": "llm", "config": {
            "model_config_id": "11111111-1111-1111-1111-111111111111",
            "prompt_template": "hi",
            "api_key": "nope"
        }}]),
    );
    assert!(validate(&credential).unwrap_err().contains("credential"));

    let positions = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "end"}],
        "ui": {"node_positions": {"start": {"x": -1, "y": 0}}}
    });
    assert!(validate(&positions).unwrap_err().contains("out of range"));
}

#[test]
fn requires_condition_branches_and_end_nodes() {
    let condition = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "choose", "type": "condition", "config": {"equals": true}},
            {"id": "yes", "type": "end", "config": {}},
            {"id": "no", "type": "end", "config": {}}
        ],
        "edges": [
            {"source": "start", "target": "choose"},
            {"source": "choose", "target": "yes", "when": true}
        ]
    });
    assert!(validate(&condition).is_err());
}

#[test]
fn http_nodes_accept_public_https_and_reject_unsafe_shapes() {
    let valid = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "fetch", "type": "http", "config": {
                "url": "https://api.example.com/v1/items",
                "method": "POST",
                "headers": {"X-Request-Id": "abc"},
                "body_template": "{\"q\":\"{{input}}\"}",
                "timeout_seconds": 10,
                "max_response_bytes": 65536,
                "compensation": {
                    "url": "https://api.example.com/v1/items/rollback",
                    "method": "POST",
                    "body_template": "{\"id\":\"{{input}}\"}"
                }
            }},
            {"id": "end", "type": "end", "config": {"input_from": "fetch"}}
        ],
        "edges": [
            {"source": "start", "target": "fetch"},
            {"source": "fetch", "target": "end"}
        ]
    });
    assert!(validate(&valid).is_ok());

    let unsafe_compensation = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "fetch", "type": "http", "config": {
                "url": "https://api.example.com/v1/items",
                "compensation": {"url": "http://127.0.0.1:9000/rollback"}
            }},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "fetch"}, {"source": "fetch", "target": "end"}]
    });
    assert!(validate(&unsafe_compensation)
        .unwrap_err()
        .contains("public HTTPS"));

    let insecure = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "fetch", "type": "http", "config": {"url": "http://127.0.0.1:8080"}},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "fetch"}, {"source": "fetch", "target": "end"}]
    });
    assert!(validate(&insecure).unwrap_err().contains("public HTTPS"));

    let credential_header = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "fetch", "type": "http", "config": {
                "url": "https://api.example.com/v1",
                "headers": {"Authorization": "Bearer x"}
            }},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "fetch"}, {"source": "fetch", "target": "end"}]
    });
    assert!(validate(&credential_header)
        .unwrap_err()
        .contains("credential"));

    let bad_method = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "fetch", "type": "http", "config": {
                "url": "https://api.example.com/v1",
                "method": "TRACE"
            }},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "fetch"}, {"source": "fetch", "target": "end"}]
    });
    assert!(validate(&bad_method).unwrap_err().contains("method"));
}

#[test]
fn retry_is_limited_to_llm_and_agent_nodes() {
    let valid = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "work", "type": "agent", "config": {
                "agent_version_id": "00000000-0000-0000-0000-000000000001",
                "retry": {"max_attempts": 2, "backoff_ms": 500}
            }},
            {"id": "end", "type": "end", "config": {"source_node": "work"}}
        ],
        "edges": [{"source": "start", "target": "work"}, {"source": "work", "target": "end"}]
    });
    assert!(validate(&valid).is_ok());
    let too_many = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "work", "type": "agent", "config": {
                "agent_version_id": "00000000-0000-0000-0000-000000000001",
                "retry": {"max_attempts": 9}
            }},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "work"}, {"source": "work", "target": "end"}]
    });
    assert!(validate(&too_many).unwrap_err().contains("max_attempts"));
}

#[test]
fn fallback_models_and_agents_are_scoped_and_unique() {
    let valid = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "work", "type": "agent", "config": {
                "agent_version_id": "00000000-0000-0000-0000-000000000001",
                "fallback_agent_version_ids": ["00000000-0000-0000-0000-000000000002"]
            }},
            {"id": "end", "type": "end", "config": {"source_node": "work"}}
        ],
        "edges": [{"source": "start", "target": "work"}, {"source": "work", "target": "end"}]
    });
    assert!(validate(&valid).is_ok());
    let wrong_type = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "work", "type": "tool", "config": {
                "capability": "stack.list_nodes",
                "fallback_model_config_ids": ["00000000-0000-0000-0000-000000000002"]
            }},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "work"}, {"source": "work", "target": "end"}]
    });
    assert!(validate(&wrong_type).unwrap_err().contains("fallbacks"));
}

#[test]
fn token_budget_is_scoped_to_agent_nodes() {
    let valid = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "work", "type": "agent", "config": {
                "agent_version_id": "00000000-0000-0000-0000-000000000001",
                "token_budget": 2000
            }},
            {"id": "end", "type": "end", "config": {"source_node": "work"}}
        ],
        "edges": [{"source": "start", "target": "work"}, {"source": "work", "target": "end"}]
    });
    assert!(validate(&valid).is_ok());
    let wrong_type = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "work", "type": "llm", "config": {
                "model_config_id": "00000000-0000-0000-0000-000000000001",
                "prompt_template": "hello",
                "token_budget": 2000
            }},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "work"}, {"source": "work", "target": "end"}]
    });
    let err = validate(&wrong_type).unwrap_err();
    assert!(err.contains("token_budget"), "{err}");
}

#[test]
fn wait_nodes_require_a_bounded_duration() {
    let valid = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "pause", "type": "wait", "config": {"duration_seconds": 5}},
            {"id": "end", "type": "end", "config": {"source_node": "pause"}}
        ],
        "edges": [{"source": "start", "target": "pause"}, {"source": "pause", "target": "end"}]
    });
    assert!(validate(&valid).is_ok());
    let too_long = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "pause", "type": "wait", "config": {"duration_seconds": 500}},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "pause"}, {"source": "pause", "target": "end"}]
    });
    assert!(validate(&too_long)
        .unwrap_err()
        .contains("duration_seconds"));
}

#[test]
fn workflow_token_budget_cannot_exceed_the_global_ceiling() {
    let valid = json!({
        "token_budget": 2000,
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "end"}]
    });
    assert!(validate(&valid).is_ok());
    let too_large = json!({
        "token_budget": 20000,
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "end"}]
    });
    assert!(validate(&too_large).unwrap_err().contains("token_budget"));
}

#[test]
fn code_nodes_require_a_supported_language_and_bounded_source() {
    let valid = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "run", "type": "code", "config": {
                "language": "python",
                "source": "print(sum(range(10)))",
                "timeout_seconds": 5
            }},
            {"id": "end", "type": "end", "config": {"input_from": "run"}}
        ],
        "edges": [{"source": "start", "target": "run"}, {"source": "run", "target": "end"}]
    });
    assert!(validate(&valid).is_ok());

    let bad_language = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "run", "type": "code", "config": {"language": "ruby", "source": "puts 1"}},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "run"}, {"source": "run", "target": "end"}]
    });
    assert!(validate(&bad_language)
        .unwrap_err()
        .contains("python or shell"));

    let oversized = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "run", "type": "code", "config": {
                "language": "shell",
                "source": "x".repeat(32_769)
            }},
            {"id": "end", "type": "end", "config": {}}
        ],
        "edges": [{"source": "start", "target": "run"}, {"source": "run", "target": "end"}]
    });
    assert!(validate(&oversized).unwrap_err().contains("32 KiB"));
}
