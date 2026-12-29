use grafr_test_support::TestWorkspace;
use oxrdf::{GraphName, NamedOrBlankNode, Term};
use oxttl::{TriGParser, TurtleParser};
use rmcp::{
    ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, ContentBlock, JsonObject, ReadResourceRequestParams,
        ResourceContents,
    },
    transport::{
        StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};

fn assert_zero_blank_nodes_in_turtle(path_label: &str, raw: &str) -> Vec<oxrdf::Triple> {
    assert!(
        !raw.contains("_:"),
        "{path_label} must not contain anonymous blank identifier syntax '_:'"
    );
    assert!(
        !raw.contains('['),
        "{path_label} must not contain anonymous '[' blank property list syntax"
    );
    let mut triples = Vec::new();
    for item in TurtleParser::new().for_slice(raw.as_bytes()) {
        let triple = item.unwrap_or_else(|err| panic!("{path_label} failed Turtle parse: {err}"));
        assert!(
            !matches!(triple.subject, NamedOrBlankNode::BlankNode(_)),
            "{path_label} contained a blank subject: {triple:?}"
        );
        assert!(
            !matches!(triple.object, Term::BlankNode(_)),
            "{path_label} contained a blank object: {triple:?}"
        );
        triples.push(triple);
    }
    triples
}

fn extract_tool_text(res: &CallToolResult) -> String {
    res.content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected text ContentBlock in CallToolResult, got {res:?}"))
}

fn extract_tool_json(res: &CallToolResult) -> serde_json::Value {
    assert_ne!(
        res.is_error,
        Some(true),
        "expected MCP tool success, got error: {}",
        extract_tool_text(res)
    );
    let text = extract_tool_text(res);
    serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("failed to parse MCP tool output as JSON ({err}):\n{text}"))
}

fn json_args(val: serde_json::Value) -> JsonObject {
    match val {
        serde_json::Value::Object(map) => map,
        other => panic!("expected JSON object args, got {other}"),
    }
}

fn assert_zero_blank_nodes_in_trig(path_label: &str, raw: &str) -> Vec<oxrdf::Quad> {
    assert!(
        !raw.contains("_:"),
        "{path_label} must not contain anonymous blank identifier syntax '_:'"
    );
    assert!(
        !raw.contains('['),
        "{path_label} must not contain anonymous '[' blank property list syntax"
    );
    let mut quads = Vec::new();
    for item in TriGParser::new().for_slice(raw.as_bytes()) {
        let quad = item.unwrap_or_else(|err| panic!("{path_label} failed TriG parse: {err}"));
        assert!(
            !matches!(quad.subject, NamedOrBlankNode::BlankNode(_)),
            "{path_label} contained a blank subject: {quad:?}"
        );
        assert!(
            !matches!(quad.object, Term::BlankNode(_)),
            "{path_label} contained a blank object: {quad:?}"
        );
        assert!(
            !matches!(quad.graph_name, GraphName::BlankNode(_)),
            "{path_label} contained a blank graph name: {quad:?}"
        );
        quads.push(quad);
    }
    quads
}

#[test]
fn plan_cli_authors_zero_blank_node_operations_evaluates_status_binds_realized_entities_and_empties_on_complete()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    // Seed initial Rust repository with a legacy dependency that we plan to replace.
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"billing-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod checkout;\npub mod legacy;\n");
    repo.write_file(
        "src/legacy.rs",
        "pub fn legacy_refund(order_id: &str) -> bool {\n    !order_id.is_empty()\n}\n",
    );
    repo.write_file(
        "src/checkout.rs",
        "use crate::legacy::legacy_refund;\n\npub fn process_return(order_id: &str) -> bool {\n    legacy_refund(order_id)\n}\n",
    );

    repo.run_grafr(&["init"]).assert_success();

    // 1. Add all four ChangeOperation types via `grafr plan add`.
    let req_entity = repo
        .run_grafr(&[
            "plan",
            "add",
            "require-entity",
            "--kind",
            "Callable",
            "--repo-path",
            "src/refunds.rs",
            "--qualified-name",
            "issue_refund",
            "--concept",
            "refunds",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let req_entity_iri = req_entity["operation_iri"]
        .as_str()
        .expect("require-entity operation_iri")
        .to_string();
    assert!(req_entity_iri.starts_with("urn:grafr:plan:require-entity:"));

    // Require `process_return` to call the planned `RequireEntity` operation placeholder IRI!
    let req_rel = repo
        .run_grafr(&[
            "plan",
            "add",
            "require-relation",
            "--from",
            "urn:grafr:entity:src/checkout.rs#process_return",
            "--to",
            &req_entity_iri,
            "--kind",
            "calls",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let req_rel_iri = req_rel["operation_iri"]
        .as_str()
        .expect("require-relation operation_iri")
        .to_string();
    assert!(req_rel_iri.starts_with("urn:grafr:plan:require-relation:"));

    // Forbid `src/checkout.rs` from depending on or calling `src/legacy.rs`.
    let forbid_rel = repo
        .run_grafr(&[
            "plan",
            "add",
            "forbid-relation",
            "--from",
            "src/checkout.rs",
            "--to",
            "src/legacy.rs",
            "--kind",
            "calls",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let forbid_rel_iri = forbid_rel["operation_iri"]
        .as_str()
        .expect("forbid-relation operation_iri")
        .to_string();
    assert!(forbid_rel_iri.starts_with("urn:grafr:plan:forbid-relation:"));

    // Attach an IntentSpec targeting the planned RequireEntity operation.
    let intent_spec = repo
        .run_grafr(&[
            "plan",
            "add",
            "intent-spec",
            "--target",
            &req_entity_iri,
            "--concept",
            "refunds",
            "--prompt",
            "Validate order_id is non-empty and emit deterministic refund confirmation.",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let intent_iri = intent_spec["operation_iri"]
        .as_str()
        .expect("intent-spec operation_iri")
        .to_string();
    assert!(intent_iri.starts_with("urn:grafr:plan:intent-spec:"));

    // 2. Verify `.grafr/desired.trig` is canonically sorted and strictly zero-blank-node.
    let desired_raw = repo.read_file(".grafr/desired.trig");
    let desired_quads = assert_zero_blank_nodes_in_trig("desired.trig", &desired_raw);
    assert!(
        desired_quads.len() >= 12,
        "expected Change Plan quads in desired.trig, got {}",
        desired_quads.len()
    );

    // 3. `grafr plan status --json` must report all operations unsatisfied before code edits.
    let initial_status = repo
        .run_grafr(&["plan", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(initial_status["active"], true);
    assert_eq!(initial_status["all_satisfied"], false);
    assert_eq!(initial_status["total_operations"], 4);
    assert_eq!(initial_status["unsatisfied_count"], 4);
    assert_eq!(initial_status["satisfied_count"], 0);

    // `grafr plan complete` (without `--force`) must fail while operations remain unsatisfied.
    repo.run_grafr(&["plan", "complete"]).assert_failure();
    assert!(
        !assert_zero_blank_nodes_in_trig("desired.trig", &repo.read_file(".grafr/desired.trig"))
            .is_empty(),
        "failed `grafr plan complete` must not wipe unsatisfied desired.trig"
    );

    // 4. Reject invalid `grafr plan bind` calls (non-RequireEntity operation or blank node IRI).
    repo.run_grafr(&[
        "plan",
        "bind",
        "--operation",
        &forbid_rel_iri,
        "--entity",
        "urn:grafr:entity:src/checkout.rs#process_return",
    ])
    .assert_failure();

    repo.run_grafr(&[
        "plan",
        "bind",
        "--operation",
        &req_entity_iri,
        "--entity",
        "_:b0",
    ])
    .assert_failure();

    // 5. Reconcile source code with a flexible implementation name (`execute_refund` in `src/refund_service.rs`),
    // wire `process_return` -> `execute_refund`, and remove the legacy call!
    repo.write_file(
        "src/lib.rs",
        "pub mod checkout;\npub mod legacy;\npub mod refund_service;\n",
    );
    repo.write_file(
        "src/refund_service.rs",
        "pub fn execute_refund(order_id: &str) -> bool {\n    !order_id.trim().is_empty()\n}\n",
    );
    repo.write_file(
        "src/checkout.rs",
        "use crate::refund_service::execute_refund;\n\npub fn process_return(order_id: &str) -> bool {\n    execute_refund(order_id)\n}\n",
    );

    // Bind the `RequireEntity` operation to the concrete realized entity via `grafr plan bind`.
    let bind_out = repo
        .run_grafr(&[
            "plan",
            "bind",
            "--operation",
            &req_entity_iri,
            "--entity",
            "urn:grafr:entity:src/refund_service.rs#execute_refund",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(bind_out["satisfied"], true);
    assert_eq!(bind_out["entity_exists_in_actual"], true);

    assert_zero_blank_nodes_in_trig(
        "desired.trig after bind",
        &repo.read_file(".grafr/desired.trig"),
    );

    // 6. Now `grafr plan status --json` must report all 4 operations (including RequireRelation & IntentSpec resolved via gr:realizedBy) satisfied!
    let converged_status = repo
        .run_grafr(&["plan", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(converged_status["all_satisfied"], true);
    assert_eq!(converged_status["total_operations"], 4);
    assert_eq!(converged_status["satisfied_count"], 4);
    assert_eq!(converged_status["unsatisfied_count"], 0);

    // 7. `grafr plan complete` clears `.grafr/desired.trig` cleanly back to empty canonical TriG at rest!
    let completed = repo
        .run_grafr(&["plan", "complete", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(completed["cleared_operations"], 4);

    let post_complete_raw = repo.read_file(".grafr/desired.trig");
    let post_complete_quads =
        assert_zero_blank_nodes_in_trig("desired.trig at rest", &post_complete_raw);
    assert!(
        post_complete_quads.is_empty(),
        "completed Change Plan must empty .grafr/desired.trig back to zero quads at rest"
    );

    let rest_status = repo
        .run_grafr(&["plan", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(rest_status["active"], false);
    assert_eq!(rest_status["all_satisfied"], true);
    assert_eq!(rest_status["total_operations"], 0);
}

#[test]
fn verify_semantic_gate_enforces_change_plan_convergence_alongside_shacl_and_governance_integrity()
{
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"orders-verify\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\npub mod legacy;\n");
    repo.write_file(
        "src/legacy.rs",
        "pub fn legacy_cancel(id: &str) -> bool {\n    !id.is_empty()\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use crate::legacy::legacy_cancel;\n\npub fn cancel_endpoint(id: &str) -> bool {\n    legacy_cancel(id)\n}\n",
    );

    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&["shapes", "add-template", "no-circular-modules"])
        .assert_success();

    let req_ent = repo
        .run_grafr(&[
            "plan",
            "add",
            "require-entity",
            "--kind",
            "Callable",
            "--intent",
            "Create cancellation domain service",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let req_ent_iri = req_ent["operation_iri"]
        .as_str()
        .expect("op iri")
        .to_string();

    repo.run_grafr(&[
        "plan",
        "add",
        "require-relation",
        "--from",
        "urn:grafr:entity:src/api.rs#cancel_endpoint",
        "--to",
        &req_ent_iri,
        "--kind",
        "calls",
    ])
    .assert_success();

    repo.run_grafr(&[
        "plan",
        "add",
        "forbid-relation",
        "--from",
        "src/api.rs",
        "--to",
        "src/legacy.rs",
    ])
    .assert_success();

    repo.git_commit_all("chore: commit active change plan and shacl shapes");

    // 1. Before reconciliation, Stage 1 Governance passes, but Stage 2 Semantic Gate MUST fail
    // because RequireEntity, RequireRelation, and ForbidRelation are unsatisfied!
    let pre_verify = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(pre_verify["passed"], false);
    assert_eq!(pre_verify["governance"]["passed"], true);
    assert_eq!(pre_verify["semantic_gate"]["passed"], false);
    assert_eq!(pre_verify["semantic_gate"]["change_plan_operations"], 3);
    assert_eq!(
        pre_verify["semantic_gate"]["unsatisfied_plan_operations"]
            .as_array()
            .expect("unsatisfied_plan_operations array")
            .len(),
        3
    );

    // 2. Reconcile source code and bind RequireEntity via `gr:realizedBy` (without committing `.grafr/desired.trig`).
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod cancellation;\npub mod legacy;\n",
    );
    repo.write_file(
        "src/cancellation.rs",
        "pub fn cancel_order(id: &str) -> bool {\n    !id.trim().is_empty()\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use crate::cancellation::cancel_order;\n\npub fn cancel_endpoint(id: &str) -> bool {\n    cancel_order(id)\n}\n",
    );

    repo.run_grafr(&[
        "plan",
        "bind",
        "--operation",
        &req_ent_iri,
        "--entity",
        "urn:grafr:entity:src/cancellation.rs#cancel_order",
    ])
    .assert_success();

    // 3. Now Stage 1 allows the uncommitted `gr:realizedBy` binding, Stage 2 verifies Change Plan + SHACL convergence, and `grafr verify --ci` exits 0!
    let post_verify = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(post_verify["passed"], true);
    assert_eq!(post_verify["governance"]["passed"], true);
    assert_eq!(post_verify["governance"]["authorized_realized_by_count"], 1);
    assert_eq!(post_verify["semantic_gate"]["passed"], true);
    assert_eq!(post_verify["semantic_gate"]["change_plan_operations"], 3);
    assert_eq!(
        post_verify["semantic_gate"]["unsatisfied_plan_operations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_stdio_and_streamable_http_transports_enforce_bearer_auth_serve_resources_and_share_daemon()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&["shapes", "add-template", "no-circular-modules"])
        .assert_success();
    repo.run_grafr(&[
        "plan",
        "add",
        "require-entity",
        "--kind",
        "Callable",
        "--repo-path",
        "src/audit.rs",
        "--qualified-name",
        "record_audit",
    ])
    .assert_success();

    let daemon_meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let port = daemon_meta["port"].as_u64().expect("daemon port") as u16;
    let token = daemon_meta["token"]
        .as_str()
        .expect("daemon token")
        .to_string();
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");
    let health_url = format!("http://127.0.0.1:{port}/health");

    // 1. Verify HTTP `/health` and `/mcp` strictly enforce `Authorization: Bearer <daemon.token>`.
    let http_client = reqwest::Client::new();
    let unauth_health = http_client
        .get(&health_url)
        .send()
        .await
        .expect("GET /health unauth");
    assert_eq!(unauth_health.status(), reqwest::StatusCode::UNAUTHORIZED);

    let auth_health = http_client
        .get(&health_url)
        .bearer_auth(&token)
        .send()
        .await
        .expect("GET /health auth");
    assert_eq!(auth_health.status(), reqwest::StatusCode::OK);

    let unauth_mcp = http_client
        .post(&mcp_url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"probe","version":"0.1.0"}}}"#)
        .send()
        .await
        .expect("POST /mcp without token");
    assert_eq!(unauth_mcp.status(), reqwest::StatusCode::UNAUTHORIZED);

    let bad_token_mcp = http_client
        .post(&mcp_url)
        .bearer_auth("wrong-session-token")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"probe","version":"0.1.0"}}}"#)
        .send()
        .await
        .expect("POST /mcp with bad token");
    assert_eq!(bad_token_mcp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Real rmcp client without Bearer token must fail handshake against `/mcp`.
    let unauth_transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(mcp_url.clone()),
    );
    assert!(
        ().serve(unauth_transport).await.is_err(),
        "unauthenticated Streamable HTTP MCP client must be rejected"
    );

    // 1b. Verify `2025-03-26` raw initialize + stateless follow-up POSTs succeed with `200 OK`,
    // emit NO `Mcp-Session-Id` header (`legacy_session_mode: false`), and advertise `grafr` package version.
    let raw_init_2025 = http_client
        .post(&mcp_url)
        .bearer_auth(&token)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(r#"{"jsonrpc":"2.0","id":10,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"raw-2025","version":"0.1.0"}}}"#)
        .send()
        .await
        .expect("POST /mcp raw 2025-03-26 initialize");
    assert_eq!(raw_init_2025.status(), reqwest::StatusCode::OK);
    assert!(
        raw_init_2025.headers().get("mcp-session-id").is_none(),
        "stateless /mcp must not emit Mcp-Session-Id for 2025-03-26 initialize"
    );
    let raw_init_body = raw_init_2025
        .text()
        .await
        .expect("read raw initialize body");
    assert!(
        raw_init_body.contains("\"name\":\"grafr\""),
        "expected serverInfo.name == \"grafr\" in raw 2025-03-26 response, got: {raw_init_body}"
    );

    let raw_tools_list = http_client
        .post(&mcp_url)
        .bearer_auth(&token)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-03-26")
        .body(r#"{"jsonrpc":"2.0","id":11,"method":"tools/list","params":{}}"#)
        .send()
        .await
        .expect("POST /mcp raw 2025-03-26 stateless tools/list");
    assert_eq!(raw_tools_list.status(), reqwest::StatusCode::OK);
    assert!(
        raw_tools_list.headers().get("mcp-session-id").is_none(),
        "stateless /mcp must not emit Mcp-Session-Id on tools/list"
    );

    // 2. Connect simultaneous real MCP clients over `grafr mcp` (stdio) AND `/mcp` (Streamable HTTP)!
    let mut stdio_cmd = tokio::process::Command::new(ws.grafr_bin());
    stdio_cmd.current_dir(repo.path()).arg("mcp");
    let stdio_transport = TokioChildProcess::new(stdio_cmd).expect("spawn grafr mcp child process");
    let stdio_client = ().serve(stdio_transport).await.expect("handshake stdio MCP client");

    let http_transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(mcp_url).auth_header(token),
    );
    let http_client_mcp =
        ().serve(http_transport)
            .await
            .expect("handshake Streamable HTTP MCP client");

    // 3. Verify `serverInfo` reports `grafr` package version plus all 7 MCP tools and 3 MCP resources on both transports.
    for (label, client) in [("stdio", &stdio_client), ("http", &http_client_mcp)] {
        let peer_info = client
            .peer_info()
            .unwrap_or_else(|| panic!("{label} missing peer_info"));
        let server_info = peer_info
            .server_info
            .as_ref()
            .unwrap_or_else(|| panic!("{label} missing server_info"));
        assert_eq!(
            server_info.name, "grafr",
            "{label} expected server_info.name == 'grafr'"
        );
        assert_eq!(
            server_info.version,
            env!("CARGO_PKG_VERSION"),
            "{label} expected server_info.version == '{}'",
            env!("CARGO_PKG_VERSION")
        );

        let tools_res = client
            .list_tools(None)
            .await
            .unwrap_or_else(|e| panic!("{label} list_tools failed: {e}"));
        let tool_names: Vec<&str> = tools_res.tools.iter().map(|t| t.name.as_ref()).collect();
        for expected_tool in [
            "get_reconciliation_plan",
            "bind_change_operation",
            "get_semantic_context",
            "list_domain_concepts",
            "propose_semantic_annotations",
            "query_sparql",
            "verify_changes",
            "search_architecture",
            "analyze_impact",
            "trace_flow",
            "get_architecture_diff",
            "propose_change_plan",
            "simulate_change_plan",
        ] {
            assert!(
                tool_names.contains(&expected_tool),
                "{label} missing MCP tool '{expected_tool}', got {tool_names:?}"
            );
        }

        let resources_res = client
            .list_resources(None)
            .await
            .unwrap_or_else(|e| panic!("{label} list_resources failed: {e}"));
        let resource_uris: Vec<&str> = resources_res
            .resources
            .iter()
            .map(|r| r.uri.as_str())
            .collect();
        assert!(resource_uris.contains(&"grafr://ontology"));
        assert!(resource_uris.contains(&"grafr://shapes"));
        assert!(resource_uris.contains(&"grafr://plan"));
        assert!(resource_uris.contains(&"grafr://plan-draft"));

        // Read `grafr://plan-draft` when absent (`application/trig` with zero quads & zero blank nodes)
        let draft_read = client
            .read_resource(ReadResourceRequestParams::new("grafr://plan-draft"))
            .await
            .expect("read grafr://plan-draft when absent");
        match &draft_read.contents[0] {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => {
                assert_eq!(uri, "grafr://plan-draft");
                assert_eq!(mime_type.as_deref(), Some("application/trig"));
                assert!(
                    text.contains("No pending Change Plan draft"),
                    "expected clear empty draft message, got: {text}"
                );
                let quads = assert_zero_blank_nodes_in_trig("grafr://plan-draft (empty)", text);
                assert!(quads.is_empty());
            }
            other => panic!("expected TextResourceContents, got {other:?}"),
        }

        // Read `grafr://ontology` (`text/turtle`)
        let ont_read = client
            .read_resource(ReadResourceRequestParams::new("grafr://ontology"))
            .await
            .expect("read grafr://ontology");
        match &ont_read.contents[0] {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => {
                assert_eq!(uri, "grafr://ontology");
                assert_eq!(mime_type.as_deref(), Some("text/turtle"));
                let triples = assert_zero_blank_nodes_in_turtle("grafr://ontology", text);
                assert!(triples.len() >= 30);
            }
            other => panic!("expected TextResourceContents, got {other:?}"),
        }

        // Read `grafr://shapes` (`text/turtle`)
        let shapes_read = client
            .read_resource(ReadResourceRequestParams::new("grafr://shapes"))
            .await
            .expect("read grafr://shapes");
        match &shapes_read.contents[0] {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => {
                assert_eq!(uri, "grafr://shapes");
                assert_eq!(mime_type.as_deref(), Some("text/turtle"));
                let triples = assert_zero_blank_nodes_in_turtle("grafr://shapes", text);
                assert!(text.contains("NoCircularModulesShape"));
                assert!(!triples.is_empty());
            }
            other => panic!("expected TextResourceContents, got {other:?}"),
        }

        // Read `grafr://plan` (`application/trig`)
        let plan_read = client
            .read_resource(ReadResourceRequestParams::new("grafr://plan"))
            .await
            .expect("read grafr://plan");
        match &plan_read.contents[0] {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => {
                assert_eq!(uri, "grafr://plan");
                assert_eq!(mime_type.as_deref(), Some("application/trig"));
                let quads = assert_zero_blank_nodes_in_trig("grafr://plan", text);
                assert!(text.contains("record_audit"));
                assert!(!quads.is_empty());
            }
            other => panic!("expected TextResourceContents, got {other:?}"),
        }
    }

    let _ = stdio_client.cancel().await;
    let _ = http_client_mcp.cancel().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_end_to_end_agent_reconciliation_workflow_converges_across_all_three_verification_stages()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let trust_ledger = ws.non_git_dir().join("reconcile-trust.json");
    let trust_str = trust_ledger.to_str().expect("utf8 trust path");
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_TRUST_STORE_PATH", trust_str);

    // Seed repository with domain, API, and a legacy module that API currently calls.
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"reconcile-app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\npub mod legacy;\n");
    repo.write_file(
        "src/legacy.rs",
        "pub fn legacy_charge(cents: u64) -> bool {\n    cents > 0\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use crate::legacy::legacy_charge;\n\npub fn checkout_handler(cents: u64) -> bool {\n    legacy_charge(cents)\n}\n",
    );

    repo.run_grafr(&["init"]).assert_success();

    // Configure a real Behavioral Gate test command and trust it via `grafr trust --yes`.
    let base_cfg = repo.read_file(".grafr/config.toml");
    let updated_cfg = base_cfg.replace(
        "[verification]\ntypecheck = []\nlint = []\ntest = []",
        "[verification]\ntypecheck = []\nlint = []\ntest = [\"test -f src/payment_gateway.rs && grep -q authorize_payment src/payment_gateway.rs\"]",
    );
    repo.write_file(".grafr/config.toml", updated_cfg);
    repo.run_grafr(&["trust", "--yes"]).assert_success();

    // Add a standing SHACL Architectural Invariant forbidding `src/payment_gateway.rs` -> `src/legacy.rs`.
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "forbid-dependency",
        "--from",
        "src/payment_gateway.rs",
        "--to",
        "src/legacy.rs",
    ])
    .assert_success();

    // Seed a Curated DomainConcept `payments` and bind `checkout_handler` to it.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> a skos:Concept ;
                    skos:prefLabel "Payments" ;
                    skos:definition "Payment authorization and settlement workflows" ;
                    gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:checkout_payments> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/api.rs#checkout_handler> ;
                    gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:interfaceFingerprint "blake3:initial" ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" .
            }
        }
        "#,
    ])
    .assert_success();

    // Author the Change Plan (`RequireEntity` + `RequireRelation` + `ForbidRelation` + `IntentSpec`) and commit baseline!
    let req_ent_json = repo
        .run_grafr(&[
            "plan",
            "add",
            "require-entity",
            "--kind",
            "Callable",
            "--concept",
            "payments",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let req_ent_iri = req_ent_json["operation_iri"]
        .as_str()
        .expect("req_ent_iri")
        .to_string();

    repo.run_grafr(&[
        "plan",
        "add",
        "require-relation",
        "--from",
        "urn:grafr:entity:src/api.rs#checkout_handler",
        "--to",
        &req_ent_iri,
        "--kind",
        "calls",
    ])
    .assert_success();

    let forbid_json = repo
        .run_grafr(&[
            "plan",
            "add",
            "forbid-relation",
            "--from",
            "src/api.rs",
            "--to",
            "src/legacy.rs",
            "--kind",
            "calls",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let forbid_iri = forbid_json["operation_iri"]
        .as_str()
        .expect("forbid_iri")
        .to_string();

    repo.run_grafr(&[
        "plan",
        "add",
        "intent-spec",
        "--target",
        &req_ent_iri,
        "--concept",
        "payments",
        "--prompt",
        "Authorize non-zero payment amounts without calling legacy_charge.",
    ])
    .assert_success();

    repo.git_commit_all("chore: commit baseline change plan, invariant, and behavioral gate");

    // Launch external coding agent MCP session via `grafr mcp` (stdio proxy to daemon).
    let mut stdio_cmd = tokio::process::Command::new(ws.grafr_bin());
    stdio_cmd
        .current_dir(repo.path())
        .env("GRAFR_TRUST_STORE_PATH", trust_str)
        .arg("mcp");
    let mcp =
        ().serve(TokioChildProcess::new(stdio_cmd).expect("spawn grafr mcp"))
            .await
            .expect("connect MCP stdio client");

    // Step 1: Agent calls `get_reconciliation_plan` -> inspects unsatisfied ops, callers, concepts, and invariants.
    let plan_res = mcp
        .call_tool(CallToolRequestParams::new("get_reconciliation_plan"))
        .await
        .expect("call get_reconciliation_plan");
    let plan_json = extract_tool_json(&plan_res);
    assert_eq!(plan_json["active"], true);
    assert_eq!(plan_json["all_satisfied"], false);
    assert_eq!(plan_json["unsatisfied_count"], 4);
    assert_eq!(plan_json["intent_specs"].as_array().unwrap().len(), 1);
    assert!(
        plan_json["affected_callers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["entity_iri"] == "urn:grafr:entity:src/api.rs#checkout_handler"),
        "expected checkout_handler in affected_callers: {plan_json}"
    );
    assert!(
        plan_json["domain_concepts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["concept_iri"] == "urn:grafr:concept:payments"),
        "expected payments DomainConcept in reconciliation context: {plan_json}"
    );
    assert!(
        plan_json["architectural_invariants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|inv| inv["shape_iri"]
                .as_str()
                .unwrap_or_default()
                .contains("ForbidDependency")),
        "expected ForbidDependency SHACL invariant in reconciliation context: {plan_json}"
    );

    // Step 2: Agent calls `verify_changes` before editing code -> fails Semantic Gate (and Behavioral Gate).
    let pre_verify_res = mcp
        .call_tool(CallToolRequestParams::new("verify_changes"))
        .await
        .expect("call verify_changes pre-edit");
    let pre_verify_json = extract_tool_json(&pre_verify_res);
    assert_eq!(pre_verify_json["passed"], false);
    assert_eq!(pre_verify_json["governance"]["passed"], true);
    assert_eq!(pre_verify_json["semantic_gate"]["passed"], false);
    assert_eq!(
        pre_verify_json["semantic_gate"]["unsatisfied_plan_operations"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    // Step 3: Agent creates `src/payment_gateway.rs`, wires `checkout_handler`, and removes legacy dependency.
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod legacy;\npub mod payment_gateway;\n",
    );
    repo.write_file(
        "src/payment_gateway.rs",
        "pub fn authorize_payment(cents: u64) -> bool {\n    cents > 0\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use crate::payment_gateway::authorize_payment;\n\npub fn checkout_handler(cents: u64) -> bool {\n    authorize_payment(cents)\n}\n",
    );

    // Verify `bind_change_operation` rejects non-RequireEntity operations and blank node IRIs cleanly.
    let bad_bind_non_req = mcp
        .call_tool(
            CallToolRequestParams::new("bind_change_operation").with_arguments(json_args(
                serde_json::json!({
                    "operation_iri": forbid_iri,
                    "realized_entity_iri": "urn:grafr:entity:src/payment_gateway.rs#authorize_payment",
                }),
            )),
        )
        .await
        .expect("call bind_change_operation on ForbidRelation");
    assert_eq!(bad_bind_non_req.is_error, Some(true));

    let bad_bind_blank = mcp
        .call_tool(
            CallToolRequestParams::new("bind_change_operation").with_arguments(json_args(
                serde_json::json!({
                    "operation_iri": req_ent_iri,
                    "realized_entity_iri": "_:anon",
                }),
            )),
        )
        .await
        .expect("call bind_change_operation with blank node");
    assert_eq!(bad_bind_blank.is_error, Some(true));

    // Step 4: Agent calls `bind_change_operation` to record `gr:realizedBy` on `req_ent_iri`.
    let bind_res = mcp
        .call_tool(
            CallToolRequestParams::new("bind_change_operation").with_arguments(json_args(
                serde_json::json!({
                    "operation_iri": req_ent_iri,
                    "realized_entity_iri": "urn:grafr:entity:src/payment_gateway.rs#authorize_payment",
                }),
            )),
        )
        .await
        .expect("call bind_change_operation");
    let bind_json = extract_tool_json(&bind_res);
    assert_eq!(bind_json["satisfied"], true);
    assert_eq!(bind_json["entity_exists_in_actual"], true);

    // Step 5: Verify tampering with plan requirements or `.grafr/shapes/*` FAILS Governance check
    // AND attempting to spoof `verify_changes` with an older/non-HEAD `baseline` is REJECTED!
    let spoof_baseline_res = mcp
        .call_tool(
            CallToolRequestParams::new("verify_changes").with_arguments(json_args(
                serde_json::json!({
                    "baseline": "HEAD~1"
                }),
            )),
        )
        .await
        .expect("call verify_changes with non-HEAD baseline");
    assert_eq!(
        spoof_baseline_res.is_error,
        Some(true),
        "verify_changes MUST reject non-HEAD baseline overrides: {spoof_baseline_res:?}"
    );

    let clean_bound_desired = repo.read_file(".grafr/desired.trig");
    repo.write_file(
        ".grafr/desired.trig",
        "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
    );
    let plan_tamper_res = mcp
        .call_tool(CallToolRequestParams::new("verify_changes"))
        .await
        .expect("verify_changes on tampered plan");
    let plan_tamper_json = extract_tool_json(&plan_tamper_res);
    assert_eq!(plan_tamper_json["passed"], false);
    assert_eq!(plan_tamper_json["governance"]["passed"], false);
    assert!(
        plan_tamper_json["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/desired.trig")
    );
    repo.write_file(".grafr/desired.trig", &clean_bound_desired);

    let orig_shapes = repo.read_file(".grafr/shapes/architecture.shacl.ttl");
    repo.write_file(
        ".grafr/shapes/architecture.shacl.ttl",
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n",
    );
    let shapes_tamper_res = mcp
        .call_tool(CallToolRequestParams::new("verify_changes"))
        .await
        .expect("verify_changes on tampered shapes");
    let shapes_tamper_json = extract_tool_json(&shapes_tamper_res);
    assert_eq!(shapes_tamper_json["passed"], false);
    assert_eq!(shapes_tamper_json["governance"]["passed"], false);
    assert!(
        shapes_tamper_json["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/shapes/architecture.shacl.ttl")
    );
    repo.write_file(".grafr/shapes/architecture.shacl.ttl", &orig_shapes);

    // Step 6: With clean baseline + `gr:realizedBy`, `verify_changes` passes ALL THREE STAGES!
    let pass_res = mcp
        .call_tool(CallToolRequestParams::new("verify_changes"))
        .await
        .expect("verify_changes post-reconciliation");
    let pass_json = extract_tool_json(&pass_res);
    assert_eq!(
        pass_json["passed"], true,
        "expected full convergence: {pass_json}"
    );
    assert_eq!(pass_json["governance"]["passed"], true);
    assert_eq!(pass_json["governance"]["authorized_realized_by_count"], 1);
    assert_eq!(pass_json["semantic_gate"]["passed"], true);
    assert_eq!(
        pass_json["semantic_gate"]["unsatisfied_plan_operations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(pass_json["behavioral_gate"]["passed"], true);
    assert_eq!(pass_json["behavioral_gate"]["configured_commands"], 1);

    let _ = mcp.cancel().await;

    // Step 7: Human runs `grafr plan complete` -> empties `.grafr/desired.trig` cleanly at rest!
    repo.run_grafr(&["plan", "complete"]).assert_success();
    let final_quads = assert_zero_blank_nodes_in_trig(
        "desired.trig at rest",
        &repo.read_file(".grafr/desired.trig"),
    );
    assert!(final_quads.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_semantic_context_domain_concepts_propose_semantic_bindings_and_readonly_sparql_tools()
{
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    // Polyglot repository: TypeScript frontend -> HTTP `/api/orders` -> Rust axum handler -> SQL `orders` table!
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"polyglot-shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nsqlx = \"0.8\"\n",
    );
    repo.write_file(
        "backend/api.rs",
        r#"use axum::Json;

pub fn validate_filter(limit: usize) -> bool {
    limit <= 100
}

#[axum::get("/api/orders")]
pub async fn list_orders() -> Json<Vec<String>> {
    let _ok = validate_filter(25);
    let _sql = "SELECT id, total_cents FROM orders";
    Json(vec![])
}

pub async fn admin_dashboard() {
    let _ = list_orders().await;
}
"#,
    );
    repo.write_file(
        "frontend/orders_client.ts",
        r#"export async function fetchOrders(): Promise<unknown> {
    const res = await fetch("/api/orders");
    return res.json();
}
"#,
    );
    repo.write_file(
        "db/schema.sql",
        "CREATE TABLE orders (\n    id TEXT PRIMARY KEY,\n    total_cents BIGINT NOT NULL\n);\n",
    );

    repo.run_grafr(&["init"]).assert_success();
    let orig_ontology_bytes = repo.read_file(".grafr/ontology.ttl");

    // Seed a Curated DomainConcept `order-fulfillment` and Curated SemanticBinding on `backend/api.rs#list_orders`.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:order-fulfillment> a skos:Concept ;
                    skos:prefLabel "Order Fulfillment" ;
                    skos:altLabel "Orders" ;
                    skos:definition "End-to-end customer order listing and fulfillment" ;
                    gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:list_orders_curated> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:backend/api.rs#list_orders> ;
                    gr:boundConcept <urn:grafr:concept:order-fulfillment> ;
                    gr:interfaceFingerprint "blake3:stale-will-reconcile" ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.run_grafr(&[
        "curate",
        "promote",
        "urn:grafr:entity:backend/api.rs#list_orders",
    ])
    .assert_success();

    let daemon_meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let port = daemon_meta["port"].as_u64().expect("port") as u16;
    let token = daemon_meta["token"].as_str().expect("token").to_string();

    let mcp = ()
        .serve(StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(format!("http://127.0.0.1:{port}/mcp"))
                .auth_header(token),
        ))
        .await
        .expect("connect HTTP MCP client");

    // 1. `list_domain_concepts`: search and curation filter.
    let concepts_res = mcp
        .call_tool(
            CallToolRequestParams::new("list_domain_concepts").with_arguments(json_args(
                serde_json::json!({
                    "query": "fulfillment",
                    "curation_state": "curated"
                }),
            )),
        )
        .await
        .expect("call list_domain_concepts");
    let concepts_json = extract_tool_json(&concepts_res);
    assert_eq!(concepts_json["total_count"], 1);
    assert_eq!(
        concepts_json["concepts"][0]["concept_iri"],
        "urn:grafr:concept:order-fulfillment"
    );
    assert_eq!(concepts_json["concepts"][0]["bound_entity_count"], 1);

    // 2. `propose_semantic_annotations`: proposes new Inferred concept + binding, while attempting
    // to overwrite the Curated `order-fulfillment` concept and Curated `list_orders` binding!
    let propose_res = mcp
        .call_tool(
            CallToolRequestParams::new("propose_semantic_annotations").with_arguments(json_args(
                serde_json::json!({
                    "agent_id": "urn:grafr:agent:claude-code",
                    "concepts": [
                        {
                            "slug": "order-fulfillment",
                            "pref_label": "TAMPERED CURATED LABEL",
                            "definition": "Should be skipped because concept is curated"
                        },
                        {
                            "slug": "storefront-ui",
                            "pref_label": "Storefront UI",
                            "alt_labels": ["Orders Frontend"],
                            "broader_slugs": ["order-fulfillment"],
                            "definition": "Browser client fetching order APIs"
                        }
                    ],
                    "bindings": [
                        {
                            "subject_entity_iri": "urn:grafr:entity:backend/api.rs#list_orders",
                            "concept_slug": "order-fulfillment",
                            "rationale": "Should be skipped because existing binding is curated"
                        },
                        {
                            "subject_entity_iri": "urn:grafr:entity:frontend/orders_client.ts#fetchOrders",
                            "concept_slug": "storefront-ui",
                            "rationale": "Fetches /api/orders from TypeScript client"
                        }
                    ]
                }),
            )),
        )
        .await
        .expect("call propose_semantic_annotations");
    let propose_json = extract_tool_json(&propose_res);
    assert_eq!(propose_json["concepts_written"], 1);
    assert_eq!(propose_json["bindings_written"], 1);
    assert_eq!(propose_json["skipped_curated_concepts"], 1);
    assert_eq!(propose_json["skipped_curated_bindings"], 1);

    // Verify `.grafr/ontology.ttl` was NEVER touched, zero blank nodes exist in `vocabulary.ttl`
    // and `semantic/frontend.trig`, `prov:*` metadata + `"inferred"` state were written, and `curated` survived!
    assert_eq!(
        repo.read_file(".grafr/ontology.ttl"),
        orig_ontology_bytes,
        "propose_semantic_annotations MUST NEVER mutate .grafr/ontology.ttl"
    );
    let vocab_raw = repo.read_file(".grafr/vocabulary.ttl");
    assert_zero_blank_nodes_in_turtle("vocabulary.ttl", &vocab_raw);
    assert!(vocab_raw.contains("Order Fulfillment"));
    assert!(!vocab_raw.contains("TAMPERED CURATED LABEL"));
    assert!(vocab_raw.contains("Storefront UI"));
    assert!(vocab_raw.contains("urn:grafr:agent:claude-code"));

    let frontend_trig = repo.read_file(".grafr/semantic/frontend.trig");
    assert_zero_blank_nodes_in_trig("semantic/frontend.trig", &frontend_trig);
    assert!(frontend_trig.contains("\"inferred\""));
    assert!(frontend_trig.contains("\"verified\""));
    assert!(frontend_trig.contains("wasAttributedTo"));
    assert!(frontend_trig.contains("generatedAtTime"));

    // 3. `get_semantic_context` by (a) DomainConcept IRI, (b) CodeEntity IRI, and (c) repo file path!
    let ctx_by_concept = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("get_semantic_context").with_arguments(json_args(
                serde_json::json!({
                    "target": "urn:grafr:concept:order-fulfillment",
                    "hops": 2
                }),
            )),
        )
        .await
        .expect("get_semantic_context by DomainConcept"),
    );
    assert_eq!(ctx_by_concept["resolved_target_kind"], "domain_concept");
    let concept_entity_iris: Vec<&str> = ctx_by_concept["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["entity_iri"].as_str().unwrap())
        .collect();
    assert!(concept_entity_iris.contains(&"urn:grafr:entity:backend/api.rs#list_orders"));
    assert!(
        concept_entity_iris.contains(&"urn:grafr:entity:frontend/orders_client.ts#fetchOrders"),
        "2-hop neighborhood from order-fulfillment must traverse cross-language HTTP ContractLink to TypeScript fetchOrders: {ctx_by_concept}"
    );
    assert!(
        concept_entity_iris.contains(&"urn:grafr:entity:db/schema.sql#orders"),
        "neighborhood must traverse SQL ContractLink to db/schema.sql#orders DataStore: {ctx_by_concept}"
    );

    let ctx_by_entity = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("get_semantic_context").with_arguments(json_args(
                serde_json::json!({
                    "target": "urn:grafr:entity:backend/api.rs#list_orders",
                    "hops": 1
                }),
            )),
        )
        .await
        .expect("get_semantic_context by CodeEntity"),
    );
    assert_eq!(ctx_by_entity["resolved_target_kind"], "code_entity");
    assert!(
        ctx_by_entity["contract_links"].as_array().unwrap().len() >= 2,
        "expected HTTP and SQL cross-language ContractLinks on list_orders: {ctx_by_entity}"
    );
    assert!(
        ctx_by_entity["inbound_callers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["entity_iri"] == "urn:grafr:entity:backend/api.rs#admin_dashboard"),
        "expected admin_dashboard in inbound_callers of list_orders: {ctx_by_entity}"
    );

    let ctx_by_path = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("get_semantic_context").with_arguments(json_args(
                serde_json::json!({
                    "target": "frontend/orders_client.ts",
                    "hops": 1
                }),
            )),
        )
        .await
        .expect("get_semantic_context by repo path"),
    );
    assert_eq!(ctx_by_path["resolved_target_kind"], "repo_path");
    assert!(
        ctx_by_path["entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["entity_iri"] == "urn:grafr:entity:frontend/orders_client.ts#fetchOrders")
    );

    // 4. `query_sparql`: executes read-only SELECT/ASK across the 5 Named Graphs and rejects SPARQL Update!
    let ask_res = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("query_sparql").with_arguments(json_args(
                serde_json::json!({
                    "query": "PREFIX gr: <https://grafr.dev/ontology/core#> ASK { GRAPH <urn:grafr:graph:actual> { <urn:grafr:entity:frontend/orders_client.ts#fetchOrders> gr:communicatesVia <urn:grafr:entity:backend/api.rs#list_orders> } }"
                }),
            )),
        )
        .await
        .expect("call query_sparql ASK"),
    );
    assert_eq!(ask_res["boolean"], true);

    let update_attempt = mcp
        .call_tool(
            CallToolRequestParams::new("query_sparql").with_arguments(json_args(
                serde_json::json!({
                    "query": "INSERT DATA { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:hacked> <http://www.w3.org/2004/02/skos/core#prefLabel> \"Hacked\" . } }"
                }),
            )),
        )
        .await
        .expect("call query_sparql with SPARQL Update");
    assert_eq!(
        update_attempt.is_error,
        Some(true),
        "query_sparql MUST reject SPARQL Update mutations"
    );

    // 5. `grafr://ontology` exposes both closed `gr:*` ontology triples and `.grafr/vocabulary.ttl` SKOS DomainConcept triples.
    let ont_and_vocab_read = mcp
        .read_resource(ReadResourceRequestParams::new("grafr://ontology"))
        .await
        .expect("read grafr://ontology with vocabulary");
    match &ont_and_vocab_read.contents[0] {
        ResourceContents::TextResourceContents {
            uri,
            mime_type,
            text,
            ..
        } => {
            assert_eq!(uri, "grafr://ontology");
            assert_eq!(mime_type.as_deref(), Some("text/turtle"));
            assert_zero_blank_nodes_in_turtle("grafr://ontology", text);
            assert!(
                text.contains("urn:grafr:concept:order-fulfillment")
                    && text.contains("urn:grafr:concept:storefront-ui"),
                "grafr://ontology must include SKOS vocabulary concepts alongside core ontology:\n{text}"
            );
            assert!(
                text.contains("CodeEntity")
                    || text.contains("https://grafr.dev/ontology/core#CodeEntity"),
                "grafr://ontology must include closed core ontology terms:\n{text}"
            );
        }
        other => panic!("expected TextResourceContents, got {other:?}"),
    }

    let _ = mcp.cancel().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_cold_start_idle_keepalive_direct_entity_matching_and_plan_force_complete() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_DAEMON_IDLE_TIMEOUT_MS", "250");

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"edge-cases\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nsqlx = \"0.8\"\n",
    );
    repo.write_file("src/domain/order.rs", "pub struct Order;\n");

    repo.run_grafr(&["init"]).assert_success();

    // Require an HttpHandler Endpoint by exact `(repoPath, qualifiedName, entityKind, hasRole)`
    // AND forbid `src/domain` from depending on external package `cargo:sqlx`.
    repo.run_grafr(&[
        "plan",
        "add",
        "require-entity",
        "--kind",
        "Endpoint",
        "--repo-path",
        "src/api/routes.rs",
        "--qualified-name",
        "create_order",
        "--role",
        "HttpHandler",
    ])
    .assert_success();

    repo.run_grafr(&[
        "plan",
        "add",
        "forbid-relation",
        "--from",
        "src/domain",
        "--to",
        "cargo:sqlx",
    ])
    .assert_success();

    // Stop the daemon completely so `grafr mcp` must cold-spawn it over `.grafr/daemon.sock`!
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    let stopped = repo
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(stopped["running"], false);

    // Cold-start `grafr mcp` with 250ms daemon idle timeout and sleep 400ms to confirm active
    // stdio MCP session holds the daemon's ActivityTracker session guard open!
    let mut stdio_cmd = tokio::process::Command::new(ws.grafr_bin());
    stdio_cmd
        .current_dir(repo.path())
        .env("GRAFR_DAEMON_IDLE_TIMEOUT_MS", "250")
        .arg("mcp");
    let mcp =
        ().serve(TokioChildProcess::new(stdio_cmd).expect("cold-spawn grafr mcp"))
            .await
            .expect("handshake cold-spawned grafr mcp");

    tokio::time::sleep(std::time::Duration::from_millis(400)).await;

    // Unknown MCP resource URI must fail cleanly without dropping the connection.
    assert!(
        mcp.read_resource(ReadResourceRequestParams::new("grafr://unknown"))
            .await
            .is_err()
    );

    // Also verify cross-origin DNS-rebinding `Origin` header is rejected on `/mcp` even with valid Bearer token!
    let daemon_meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let port = daemon_meta["port"].as_u64().expect("port") as u16;
    let token = daemon_meta["token"].as_str().expect("token");
    let evil_origin_resp = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/health"))
        .bearer_auth(token)
        .header("origin", "https://evil.example")
        .send()
        .await
        .expect("send evil origin probe");
    assert_eq!(
        evil_origin_resp.status(),
        reqwest::StatusCode::FORBIDDEN,
        "non-loopback Origin header must be rejected with 403 Forbidden"
    );

    // Create `src/api/routes.rs#create_order` matching exact `(repoPath, qualifiedName, Endpoint, HttpHandler)`
    // — must auto-satisfy `RequireEntity` directly WITHOUT calling `bind_change_operation`!
    repo.write_file(
        "src/api/routes.rs",
        "#[axum::post(\"/api/orders\")]\npub async fn create_order() {}\n",
    );

    let plan_after_direct = extract_tool_json(
        &mcp.call_tool(CallToolRequestParams::new("get_reconciliation_plan"))
            .await
            .expect("get_reconciliation_plan after direct match"),
    );
    assert_eq!(
        plan_after_direct["all_satisfied"], true,
        "RequireEntity with matching (repoPath, qualifiedName, Endpoint, HttpHandler) must satisfy directly: {plan_after_direct}"
    );

    // Introduce a Resolved forbidden dependency `src/domain/order.rs` -> `sqlx::PgPool` and verify
    // `get_reconciliation_plan` detects the violation, then test `grafr plan complete --force`.
    repo.write_file(
        "src/domain/order.rs",
        "use sqlx::PgPool;\n\npub fn leaked_db_dep(_pool: &PgPool) {}\n",
    );
    let plan_violated = extract_tool_json(
        &mcp.call_tool(CallToolRequestParams::new("get_reconciliation_plan"))
            .await
            .expect("get_reconciliation_plan on sqlx violation"),
    );
    assert_eq!(plan_violated["all_satisfied"], false);
    assert_eq!(plan_violated["unsatisfied_count"], 1);

    let _ = mcp.cancel().await;

    // `grafr plan complete` without `--force` refuses, while `grafr plan complete --force` clears `desired.trig`.
    repo.run_grafr(&["plan", "complete"]).assert_failure();
    repo.run_grafr(&["plan", "complete", "--force"])
        .assert_success();
    assert!(
        assert_zero_blank_nodes_in_trig("desired.trig", &repo.read_file(".grafr/desired.trig"))
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_get_semantic_context_includes_heuristic_inbound_callers_only_when_requested() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"heuristic-ctx\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/lib.rs",
        "pub mod target;\npub mod resolved;\npub mod heuristic;\n",
    );
    repo.write_file("src/target.rs", "pub fn target_op() {}\n");
    repo.write_file(
        "src/resolved.rs",
        "use crate::target::target_op;\n\npub fn resolved_caller() {\n    target_op();\n}\n",
    );
    repo.write_file(
        "src/heuristic.rs",
        "pub struct DynCtx;\n\npub fn heuristic_caller(ctx: DynCtx) {\n    ctx.target_op();\n}\n",
    );
    repo.run_grafr(&["init"]).assert_success();

    let mut stdio_cmd = tokio::process::Command::new(ws.grafr_bin());
    stdio_cmd.current_dir(repo.path()).arg("mcp");
    let mcp =
        ().serve(TokioChildProcess::new(stdio_cmd).expect("spawn grafr mcp"))
            .await
            .expect("connect MCP client");

    let default_ctx = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("get_semantic_context").with_arguments(json_args(
                serde_json::json!({
                    "target": "urn:grafr:entity:src/target.rs#target_op",
                    "hops": 1,
                    "include_heuristic": false
                }),
            )),
        )
        .await
        .expect("get_semantic_context default"),
    );
    let default_callers: Vec<&str> = default_ctx["inbound_callers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["entity_iri"].as_str().unwrap())
        .collect();
    assert!(
        default_callers.contains(&"urn:grafr:entity:src/resolved.rs#resolved_caller"),
        "expected resolved_caller in default inbound_callers: {default_ctx}"
    );
    assert!(
        !default_callers.contains(&"urn:grafr:entity:src/heuristic.rs#heuristic_caller"),
        "include_heuristic=false must exclude heuristic inbound_callers: {default_ctx}"
    );

    let heuristic_ctx = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("get_semantic_context").with_arguments(json_args(
                serde_json::json!({
                    "target": "urn:grafr:entity:src/target.rs#target_op",
                    "hops": 1,
                    "include_heuristic": true
                }),
            )),
        )
        .await
        .expect("get_semantic_context include_heuristic=true"),
    );
    let heuristic_callers: Vec<&str> = heuristic_ctx["inbound_callers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["entity_iri"].as_str().unwrap())
        .collect();
    assert!(heuristic_callers.contains(&"urn:grafr:entity:src/resolved.rs#resolved_caller"));
    assert!(
        heuristic_callers.contains(&"urn:grafr:entity:src/heuristic.rs#heuristic_caller"),
        "include_heuristic=true must include heuristic inbound_callers: {heuristic_ctx}"
    );

    let _ = mcp.cancel().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_v2_search_impact_flow_and_architecture_diff_across_stdio_and_http() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"v2-explore\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\npub mod service;\n");
    repo.write_file(
        "src/service.rs",
        "/// Validates and persists a customer order.\npub fn create_order(customer_id: &str) -> bool {\n    let _sql = \"SELECT id FROM orders\";\n    !customer_id.is_empty()\n}\n\npub fn legacy_helper() -> bool {\n    true\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use axum::Json;\nuse crate::service::create_order;\n\n#[axum::post(\"/api/orders\")]\npub async fn post_order() -> Json<bool> {\n    Json(create_order(\"cust_1\"))\n}\n",
    );
    repo.write_file(
        "frontend/orders.ts",
        "export async function submitOrder(): Promise<unknown> {\n    const res = await fetch(\"/api/orders\", { method: \"POST\" });\n    return res.json();\n}\n",
    );
    repo.write_file(
        "db/schema.sql",
        "CREATE TABLE orders (\n    id TEXT PRIMARY KEY\n);\n",
    );
    repo.write_file(
        "tests/orders_test.rs",
        "use v2_explore::service::create_order;\n\n#[test]\nfn test_create_order() {\n    assert!(create_order(\"c1\"));\n}\n",
    );

    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "forbid-dependency",
        "--from",
        "src/api.rs",
        "--to",
        "src/legacy_only.rs",
    ])
    .assert_success();

    // Seed Curated DomainConcept + SemanticBinding with rdfs:comment rationale + active ScopeFence.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:orders> a skos:Concept ;
                    skos:prefLabel "Order Processing" ;
                    skos:definition "Customer order submission and persistence" ;
                    gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:create_order_orders> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/service.rs#create_order> ;
                    gr:boundConcept <urn:grafr:concept:orders> ;
                    gr:interfaceFingerprint "blake3:initial-seeded" ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" ;
                    rdfs:comment "Core order validation and storage workflow" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.run_grafr(&[
        "curate",
        "promote",
        "urn:grafr:entity:src/service.rs#create_order",
    ])
    .assert_success();
    repo.run_grafr(&["plan", "add", "scope-fence", "--allow", "src/service.rs"])
        .assert_success();
    repo.git_commit_all("chore: commit baseline v2 exploration fixture");

    let daemon_meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let port = daemon_meta["port"].as_u64().expect("port") as u16;
    let token = daemon_meta["token"].as_str().expect("token").to_string();

    let mut stdio_cmd = tokio::process::Command::new(ws.grafr_bin());
    stdio_cmd.current_dir(repo.path()).arg("mcp");
    let stdio_mcp =
        ().serve(TokioChildProcess::new(stdio_cmd).expect("spawn grafr mcp"))
            .await
            .expect("connect stdio MCP");

    let http_mcp = ()
        .serve(StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(format!("http://127.0.0.1:{port}/mcp"))
                .auth_header(token),
        ))
        .await
        .expect("connect HTTP MCP");

    for (label, mcp) in [("stdio", &stdio_mcp), ("http", &http_mcp)] {
        // 1. `search_architecture`: search across symbols/concepts/contracts + plain-English rationales + verifies_test_count.
        let search_sym = extract_tool_json(
            &mcp.call_tool(
                CallToolRequestParams::new("search_architecture").with_arguments(json_args(
                    serde_json::json!({
                        "query": "create_order",
                        "scope": "symbol",
                        "limit": 10
                    }),
                )),
            )
            .await
            .expect("search_architecture symbol"),
        );
        let sym_hit = search_sym["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "urn:grafr:entity:src/service.rs#create_order")
            .unwrap_or_else(|| panic!("{label} missing create_order in search: {search_sym}"));
        assert_eq!(sym_hit["parent_concept_label"], "Order Processing");
        assert_eq!(sym_hit["parent_module_label"], "src/service.rs");
        assert!(
            sym_hit["verifies_test_count"].as_u64().unwrap() >= 1,
            "{label} expected gr:verifies test count >= 1: {sym_hit}"
        );
        assert!(
            sym_hit["rationales"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r.as_str().unwrap_or("").contains("Core order validation")),
            "{label} expected rdfs:comment rationale: {sym_hit}"
        );

        let search_contract = extract_tool_json(
            &mcp.call_tool(
                CallToolRequestParams::new("search_architecture").with_arguments(json_args(
                    serde_json::json!({
                        "query": "sql:orders",
                        "scope": "contract"
                    }),
                )),
            )
            .await
            .expect("search_architecture contract"),
        );
        assert!(
            search_contract["total_matches"].as_u64().unwrap() >= 1,
            "{label} expected contract match for sql:orders: {search_contract}"
        );

        // Test entities hidden by default, shown when `include_tests: true`.
        let search_test_hidden = extract_tool_json(
            &mcp.call_tool(
                CallToolRequestParams::new("search_architecture").with_arguments(json_args(
                    serde_json::json!({
                        "query": "test_create_order",
                        "include_tests": false
                    }),
                )),
            )
            .await
            .expect("search_architecture exclude tests"),
        );
        assert_eq!(search_test_hidden["total_matches"], 0);

        let search_test_shown = extract_tool_json(
            &mcp.call_tool(
                CallToolRequestParams::new("search_architecture").with_arguments(json_args(
                    serde_json::json!({
                        "query": "test_create_order",
                        "include_tests": true
                    }),
                )),
            )
            .await
            .expect("search_architecture include tests"),
        );
        assert_eq!(search_test_shown["total_matches"], 1);

        // Invalid scope fails cleanly.
        let bad_scope = mcp
            .call_tool(
                CallToolRequestParams::new("search_architecture").with_arguments(json_args(
                    serde_json::json!({
                        "query": "orders",
                        "scope": "invalid_scope"
                    }),
                )),
            )
            .await
            .expect("search_architecture invalid scope");
        assert_eq!(bad_scope.is_error, Some(true));

        // 2. `analyze_impact`: reverse-BFS blast radius from `src/service.rs#create_order`.
        let impact =
            extract_tool_json(
                &mcp.call_tool(CallToolRequestParams::new("analyze_impact").with_arguments(
                    json_args(serde_json::json!({
                        "target": "src/service.rs#create_order",
                        "depth": 3
                    })),
                ))
                .await
                .expect("analyze_impact"),
            );
        assert!(
            impact["direct_caller_count"].as_u64().unwrap() >= 1,
            "{label} expected direct callers: {impact}"
        );
        assert!(
            impact["transitive_caller_count"].as_u64().unwrap() >= 2,
            "{label} expected transitive callers across HTTP ContractLink: {impact}"
        );
        assert!(
            impact["affected_endpoints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["entity_iri"] == "urn:grafr:entity:src/api.rs#post_order"),
            "{label} expected post_order in affected_endpoints: {impact}"
        );
        assert!(
            impact["affected_capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["concept_iri"] == "urn:grafr:concept:orders"),
            "{label} expected orders in affected_capabilities: {impact}"
        );
        assert!(
            !impact["applicable_invariants"]
                .as_array()
                .unwrap()
                .is_empty(),
            "{label} expected applicable SHACL invariants: {impact}"
        );
        assert!(impact["edge_confidence_summary"]["resolved_percentage"].is_u64());

        // 3. `trace_flow`: bounded upstream + downstream across Rust calls & HTTP/SQL ContractLinks.
        let flow = extract_tool_json(
            &mcp.call_tool(
                CallToolRequestParams::new("trace_flow").with_arguments(json_args(
                    serde_json::json!({
                        "target": "urn:grafr:entity:src/api.rs#post_order",
                        "direction": "both",
                        "depth": 2
                    }),
                )),
            )
            .await
            .expect("trace_flow"),
        );
        assert!(
            flow["upstream_steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["node_iri"] == "urn:grafr:entity:frontend/orders.ts#submitOrder"),
            "{label} expected TS submitOrder upstream of post_order: {flow}"
        );
        assert!(
            flow["downstream_steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["node_iri"] == "urn:grafr:entity:src/service.rs#create_order"),
            "{label} expected create_order downstream of post_order: {flow}"
        );

        let bad_dir = mcp
            .call_tool(
                CallToolRequestParams::new("trace_flow").with_arguments(json_args(
                    serde_json::json!({
                        "target": "urn:grafr:entity:src/api.rs#post_order",
                        "direction": "sideways"
                    }),
                )),
            )
            .await
            .expect("trace_flow invalid direction");
        assert_eq!(bad_dir.is_error, Some(true));
    }

    // 4. Mutate working tree relative to HEAD and inspect `get_architecture_diff`:
    //    - Modify `create_order` signature -> interface_changed_entities + newly_drifted_bindings
    //    - Remove `legacy_helper` -> removed_entities
    //    - Add `pub fn new_public_fn` without SemanticBinding -> added_entities + undocumented_public_entities
    //    - Add `src/out_of_scope.rs` -> out_of_scope_paths (violating ScopeFence)
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod out_of_scope;\npub mod service;\n",
    );
    repo.write_file(
        "src/service.rs",
        "/// Validates and persists a customer order.\npub fn create_order(customer_id: &str, priority: u8) -> bool {\n    let _sql = \"SELECT id FROM orders\";\n    !customer_id.is_empty() && priority > 0\n}\n\npub fn new_public_fn(x: i32) -> i32 {\n    x + 1\n}\n",
    );
    repo.write_file(
        "src/out_of_scope.rs",
        "pub fn rogue_helper() -> bool {\n    false\n}\n",
    );

    // Reject non-HEAD baseline cleanly.
    let bad_baseline = stdio_mcp
        .call_tool(
            CallToolRequestParams::new("get_architecture_diff").with_arguments(json_args(
                serde_json::json!({
                    "baseline": "HEAD~1"
                }),
            )),
        )
        .await
        .expect("get_architecture_diff invalid baseline");
    assert_eq!(bad_baseline.is_error, Some(true));

    let diff = extract_tool_json(
        &http_mcp
            .call_tool(
                CallToolRequestParams::new("get_architecture_diff").with_arguments(json_args(
                    serde_json::json!({
                        "baseline": "HEAD"
                    }),
                )),
            )
            .await
            .expect("get_architecture_diff HEAD"),
    );
    assert_eq!(diff["baseline"], "HEAD");
    assert_eq!(diff["has_head_commit"], true);
    assert!(
        diff["added_entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["entity_iri"] == "urn:grafr:entity:src/service.rs#new_public_fn"),
        "expected new_public_fn in added_entities: {diff}"
    );
    assert!(
        diff["removed_entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["entity_iri"] == "urn:grafr:entity:src/service.rs#legacy_helper"),
        "expected legacy_helper in removed_entities: {diff}"
    );
    assert!(
        diff["interface_changed_entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["entity_iri"] == "urn:grafr:entity:src/service.rs#create_order"),
        "expected create_order in interface_changed_entities: {diff}"
    );
    assert!(
        diff["undocumented_public_entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["entity_iri"] == "urn:grafr:entity:src/service.rs#new_public_fn"),
        "expected new_public_fn in undocumented_public_entities: {diff}"
    );
    assert!(
        diff["newly_drifted_bindings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["subject_entity_iri"] == "urn:grafr:entity:src/service.rs#create_order"),
        "expected create_order binding in newly_drifted_bindings: {diff}"
    );
    assert!(
        diff["out_of_scope_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "src/out_of_scope.rs"),
        "expected src/out_of_scope.rs in out_of_scope_paths: {diff}"
    );
    assert!(
        diff["affected_capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "Order Processing"),
        "expected Order Processing in affected_capabilities: {diff}"
    );

    let _ = stdio_mcp.cancel().await;
    let _ = http_mcp.cancel().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_v2_plan_drafting_simulation_human_approval_and_verify_modes() {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let ws = TestWorkspace::new().expect("create test workspace");
    let trust_ledger = ws.non_git_dir().join("draft-verify-trust.json");
    let trust_str = trust_ledger.to_str().expect("utf8 trust path");
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_TRUST_STORE_PATH", trust_str);

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"plan-draft-app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\npub mod legacy;\n");
    repo.write_file(
        "src/legacy.rs",
        "pub fn legacy_pay(cents: u64) -> bool {\n    cents > 0\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "pub fn checkout(cents: u64) -> bool {\n    cents > 0\n}\n",
    );

    repo.run_grafr(&["init"]).assert_success();

    // Configure both full `[verification]` and `[verification.scoped]` commands and trust them.
    let base_cfg = repo.read_file(".grafr/config.toml");
    let updated_cfg = base_cfg.replace(
        "[verification]\ntypecheck = []\nlint = []\ntest = []",
        "[verification]\ntypecheck = []\nlint = []\ntest = [\"test -f src/billing_v2.rs && grep -q charge_v2 src/billing_v2.rs\"]\n\n[verification.scoped]\n\"src/billing_v2.rs\" = [\"grep -q charge_v2 src/billing_v2.rs\"]",
    );
    repo.write_file(".grafr/config.toml", updated_cfg);
    repo.run_grafr(&["trust", "--yes"]).assert_success();

    // Standing SHACL invariant: `src/api.rs` must NEVER depend on `src/legacy.rs`.
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "forbid-dependency",
        "--from",
        "src/api.rs",
        "--to",
        "src/legacy.rs",
    ])
    .assert_success();
    repo.git_commit_all("chore: baseline repo with SHACL invariant and trusted gates");

    let initial_desired = repo.read_file(".grafr/desired.trig");
    let daemon_meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let port = daemon_meta["port"].as_u64().expect("port") as u16;
    let token = daemon_meta["token"].as_str().expect("token").to_string();

    // Subscribe to WebSocket `/api/v1/events` so we observe live `plan_draft_updated` broadcasts!
    let ws_url = format!("ws://127.0.0.1:{port}/api/v1/events");
    let mut ws_req = ws_url.into_client_request().unwrap();
    ws_req.headers_mut().insert(
        "Origin",
        format!("http://127.0.0.1:{port}").parse().unwrap(),
    );
    ws_req
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws_stream, upgrade_resp) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("connect WS /api/v1/events");
    assert_eq!(upgrade_resp.status().as_u16(), 101);

    // Connect external coding agent via Streamable HTTP `/mcp`.
    let mcp = ()
        .serve(StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(format!("http://127.0.0.1:{port}/mcp"))
                .auth_header(token),
        ))
        .await
        .expect("connect HTTP MCP client");

    // 1. Dry-run `simulate_change_plan` with inline `candidate_operations` writes NOTHING to disk.
    let dry_run = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("simulate_change_plan").with_arguments(json_args(
                serde_json::json!({
                    "candidate_operations": {
                        "require_relations": [
                            {
                                "source": "urn:grafr:entity:src/api.rs#checkout",
                                "target": "urn:grafr:entity:src/legacy.rs#legacy_pay",
                                "relation_kind": "calls"
                            }
                        ]
                    }
                }),
            )),
        )
        .await
        .expect("simulate_change_plan inline violation"),
    );
    assert_eq!(dry_run["predicted_passed"], false);
    assert!(!dry_run["new_violations"].as_array().unwrap().is_empty());
    assert!(!repo.path().join(".grafr/plan-draft.trig").exists());
    assert_eq!(repo.read_file(".grafr/desired.trig"), initial_desired);

    // 2. Agent calls `propose_change_plan` with a violating draft -> writes ONLY `.grafr/plan-draft.trig`,
    //    leaves `.grafr/desired.trig` untouched, reports `predicted_passed: false`, and broadcasts `plan_draft_updated`.
    let bad_draft = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("propose_change_plan").with_arguments(json_args(
                serde_json::json!({
                    "summary": "Initial draft accidentally referencing legacy",
                    "agent_id": "codex-agent",
                    "require_entities": [
                        {
                            "entity_kind": "Callable",
                            "repo_path": "src/legacy.rs",
                            "qualified_name": "legacy_pay_v2",
                            "intent_prompt": "Add helper in legacy"
                        }
                    ],
                    "require_relations": [
                        {
                            "source": "urn:grafr:entity:src/api.rs#checkout",
                            "target": "urn:grafr:entity:src/legacy.rs#legacy_pay_v2",
                            "relation_kind": "calls"
                        }
                    ]
                }),
            )),
        )
        .await
        .expect("propose_change_plan violating draft"),
    );
    assert_eq!(bad_draft["draft_path"], ".grafr/plan-draft.trig");
    assert_eq!(bad_draft["agent_id"], "urn:grafr:agent:mcp:codex-agent");
    assert_eq!(bad_draft["approval_required"], true);
    assert_eq!(bad_draft["simulation"]["predicted_passed"], false);
    assert!(
        !bad_draft["simulation"]["new_violations"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(repo.read_file(".grafr/desired.trig"), initial_desired);
    let draft_trig_1 = repo.read_file(".grafr/plan-draft.trig");
    assert_zero_blank_nodes_in_trig("plan-draft.trig (bad)", &draft_trig_1);
    assert!(draft_trig_1.contains("wasAttributedTo"));
    assert!(draft_trig_1.contains("urn:grafr:agent:mcp:codex-agent"));

    // Confirm WebSocket received `plan_draft_updated`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut saw_draft_event = false;
    while std::time::Instant::now() < deadline {
        if let Ok(Some(Ok(WsMessage::Text(txt)))) =
            tokio::time::timeout(std::time::Duration::from_millis(500), ws_stream.next()).await
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt)
            && val["event"] == "plan_draft_updated"
        {
            saw_draft_event = true;
            break;
        }
    }
    assert!(
        saw_draft_event,
        "expected live plan_draft_updated WebSocket event"
    );

    // `grafr://plan-draft` exposes the staged draft.
    let draft_res = mcp
        .read_resource(ReadResourceRequestParams::new("grafr://plan-draft"))
        .await
        .expect("read grafr://plan-draft");
    match &draft_res.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => {
            assert_zero_blank_nodes_in_trig("grafr://plan-draft", text);
            assert!(text.contains("legacy_pay_v2"));
        }
        other => panic!("expected TextResourceContents, got {other:?}"),
    }

    // `simulate_change_plan` with `source: "draft"` matches the staged draft violation.
    let sim_bad_draft = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("simulate_change_plan")
                .with_arguments(json_args(serde_json::json!({ "source": "draft" }))),
        )
        .await
        .expect("simulate_change_plan draft"),
    );
    assert_eq!(sim_bad_draft["predicted_passed"], false);

    // 3. Agent iterates: tests clean candidate via `simulate_change_plan` -> 0 violations,
    //    then calls `propose_change_plan` to overwrite `.grafr/plan-draft.trig` cleanly.
    let clean_sim = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("simulate_change_plan").with_arguments(json_args(
                serde_json::json!({
                    "candidate_operations": {
                        "require_entities": [
                            {
                                "entity_kind": "Callable",
                                "repo_path": "src/billing_v2.rs",
                                "qualified_name": "charge_v2",
                                "intent_prompt": "Implement v2 charge service"
                            }
                        ],
                        "require_relations": [
                            {
                                "source": "urn:grafr:entity:src/api.rs#checkout",
                                "target": "urn:grafr:entity:src/billing_v2.rs#charge_v2",
                                "relation_kind": "calls"
                            }
                        ]
                    }
                }),
            )),
        )
        .await
        .expect("simulate clean candidate"),
    );
    assert_eq!(clean_sim["predicted_passed"], true);
    assert!(clean_sim["new_violations"].as_array().unwrap().is_empty());

    let clean_draft = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("propose_change_plan").with_arguments(json_args(
                serde_json::json!({
                    "summary": "Clean billing_v2 migration plan",
                    "agent_id": "codex-agent",
                    "require_entities": [
                        {
                            "entity_kind": "Callable",
                            "repo_path": "src/billing_v2.rs",
                            "qualified_name": "charge_v2",
                            "intent_prompt": "Implement v2 charge service"
                        }
                    ],
                    "require_relations": [
                        {
                            "source": "urn:grafr:entity:src/api.rs#checkout",
                            "target": "urn:grafr:entity:src/billing_v2.rs#charge_v2",
                            "relation_kind": "calls"
                        }
                    ]
                }),
            )),
        )
        .await
        .expect("propose_change_plan clean draft"),
    );
    assert_eq!(clean_draft["simulation"]["predicted_passed"], true);
    assert_eq!(clean_draft["operation_count"], 2);
    assert_eq!(repo.read_file(".grafr/desired.trig"), initial_desired);

    // Agent CANNOT bind draft operation before human approval, and CANNOT mutate desired.trig via SPARQL.
    let draft_op_iri = clean_draft["operation_iris"][0].as_str().unwrap();
    let unapproved_bind = mcp
        .call_tool(
            CallToolRequestParams::new("bind_change_operation").with_arguments(json_args(
                serde_json::json!({
                    "operation_iri": draft_op_iri,
                    "realized_entity_iri": "urn:grafr:entity:src/billing_v2.rs#charge_v2"
                }),
            )),
        )
        .await
        .expect("bind before approval");
    assert_eq!(unapproved_bind.is_error, Some(true));

    let sparql_tamper = mcp
        .call_tool(
            CallToolRequestParams::new("query_sparql").with_arguments(json_args(
                serde_json::json!({
                    "query": "INSERT DATA { GRAPH <urn:grafr:graph:desired> { <urn:grafr:plan:self> a <https://grafr.dev/ontology/core#RequireEntity> . } }"
                }),
            )),
        )
        .await
        .expect("query_sparql tamper desired");
    assert_eq!(sparql_tamper.is_error, Some(true));

    // 4. Human runs `grafr plan approve` -> promotes `.grafr/plan-draft.trig` -> `.grafr/desired.trig` and clears draft!
    let approved = repo
        .run_grafr(&["plan", "approve", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(approved["active"], true);
    assert_eq!(approved["total_operations"], 2);
    assert!(!repo.path().join(".grafr/plan-draft.trig").exists());
    repo.git_commit_all("chore: human approved Change Plan");

    // 5. Agent reconciles source code and verifies with `mode: "fast"`, `"affected"`, and `"full"`.
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod billing_v2;\npub mod legacy;\n",
    );
    repo.write_file(
        "src/billing_v2.rs",
        "pub fn charge_v2(cents: u64) -> bool {\n    cents > 0\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use crate::billing_v2::charge_v2;\n\npub fn checkout(cents: u64) -> bool {\n    charge_v2(cents)\n}\n",
    );

    let bind_res = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("bind_change_operation").with_arguments(json_args(
                serde_json::json!({
                    "operation_iri": draft_op_iri,
                    "realized_entity_iri": "urn:grafr:entity:src/billing_v2.rs#charge_v2"
                }),
            )),
        )
        .await
        .expect("bind approved RequireEntity"),
    );
    assert_eq!(bind_res["satisfied"], true);

    // Invalid verify mode rejected cleanly.
    let bad_mode = mcp
        .call_tool(
            CallToolRequestParams::new("verify_changes")
                .with_arguments(json_args(serde_json::json!({ "mode": "bogus" }))),
        )
        .await
        .expect("verify_changes invalid mode");
    assert_eq!(bad_mode.is_error, Some(true));

    // `mode: "fast"` skips Stage 3 Behavioral Gate.
    let fast_verify = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("verify_changes")
                .with_arguments(json_args(serde_json::json!({ "mode": "fast" }))),
        )
        .await
        .expect("verify_changes fast"),
    );
    assert_eq!(fast_verify["passed"], true);
    assert_eq!(fast_verify["mode"], "fast");
    assert_eq!(fast_verify["scope_fence_passed"], true);
    assert_eq!(fast_verify["behavioral_gate"]["skipped"], true);
    assert_eq!(
        fast_verify["behavioral_gate"]["trust_status"],
        "skipped_fast_mode"
    );

    // `mode: "affected"` runs scoped verification for changed `src/billing_v2.rs`.
    let affected_verify = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("verify_changes")
                .with_arguments(json_args(serde_json::json!({ "mode": "affected" }))),
        )
        .await
        .expect("verify_changes affected"),
    );
    assert_eq!(affected_verify["passed"], true);
    assert_eq!(affected_verify["mode"], "affected");
    assert_eq!(affected_verify["behavioral_gate"]["skipped"], false);
    assert_eq!(
        affected_verify["behavioral_gate"]["results"][0]["phase"],
        "scoped"
    );

    // `mode: "full"` runs all 3 stages.
    let full_verify = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("verify_changes")
                .with_arguments(json_args(serde_json::json!({ "mode": "full" }))),
        )
        .await
        .expect("verify_changes full"),
    );
    assert_eq!(full_verify["passed"], true);
    assert_eq!(full_verify["mode"], "full");
    assert_eq!(full_verify["scope_fence_passed"], true);
    assert_eq!(full_verify["behavioral_gate"]["passed"], true);
    assert_eq!(
        full_verify["behavioral_gate"]["results"][0]["phase"],
        "test"
    );
    assert!(full_verify["edge_confidence_summary"]["resolved_percentage"].is_u64());
    assert!(full_verify["test_evidence_summary"]["verified_with_test"].is_u64());

    let _ = mcp.cancel().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_v2_get_semantic_context_ranking_summary_and_truncation() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"context-budget\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\n",
    );
    let mut mod_rs = String::from(
        "use axum::Json;\n\npub struct ExportedFacade {\n    pub ok: bool,\n}\n\n/// Seed coordinator function.\npub fn seed_hub() -> ExportedFacade {\n    let _x = helper_01();\n    let _y = helper_02();\n    let _z = helper_03();\n    let _w = helper_04();\n    let _u = helper_05();\n    let _v = helper_06();\n    let _a = plan_target_fn();\n    ExportedFacade { ok: true }\n}\n\n#[axum::get(\"/api/health\")]\npub async fn health_endpoint() -> Json<bool> {\n    let _ = seed_hub();\n    Json(true)\n}\n\npub fn plan_target_fn() -> bool {\n    true\n}\n",
    );
    for i in 1..=10 {
        mod_rs.push_str(&format!(
            "/// Helper {i}.\nfn helper_{i:02}() -> bool {{\n    true\n}}\n"
        ));
    }
    repo.write_file("src/lib.rs", mod_rs);
    repo.run_grafr(&["init"]).assert_success();

    // Seed SemanticBinding on seed_hub and an active Change Plan targeting `plan_target_fn`.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:core-hub> a skos:Concept ;
                    skos:prefLabel "Core Hub" ;
                    gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:seed_hub_core> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/lib.rs#seed_hub> ;
                    gr:boundConcept <urn:grafr:concept:core-hub> ;
                    gr:interfaceFingerprint "blake3:seed" ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" ;
                    rdfs:comment "Central coordinator function" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.run_grafr(&[
        "plan",
        "add",
        "freeze-interface",
        "--target",
        "src/lib.rs#plan_target_fn",
        "--fingerprint",
        "blake3:dummy",
    ])
    .assert_success();

    let mut stdio_cmd = tokio::process::Command::new(ws.grafr_bin());
    stdio_cmd.current_dir(repo.path()).arg("mcp");
    let mcp =
        ().serve(TokioChildProcess::new(stdio_cmd).expect("spawn grafr mcp"))
            .await
            .expect("connect stdio MCP");

    // 1. Invalid `detail_level` is rejected cleanly.
    let bad_detail = mcp
        .call_tool(
            CallToolRequestParams::new("get_semantic_context").with_arguments(json_args(
                serde_json::json!({
                    "target": "urn:grafr:entity:src/lib.rs#seed_hub",
                    "detail_level": "verbose"
                }),
            )),
        )
        .await
        .expect("get_semantic_context invalid detail_level");
    assert_eq!(bad_detail.is_error, Some(true));

    // 2. Truncated `summary` mode with `max_entities: 4`:
    //    Seed -> public Endpoint & public TypeDefinition -> Change Plan target outrank private helpers!
    let summary_ctx = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("get_semantic_context").with_arguments(json_args(
                serde_json::json!({
                    "target": "urn:grafr:entity:src/lib.rs#seed_hub",
                    "hops": 2,
                    "detail_level": "summary",
                    "max_entities": 4
                }),
            )),
        )
        .await
        .expect("get_semantic_context summary truncated"),
    );
    assert_eq!(summary_ctx["detail_level"], "summary");
    assert_eq!(summary_ctx["max_entities"], 4);
    assert_eq!(summary_ctx["truncated"], true);
    let total_matching = summary_ctx["total_matching_entities"].as_u64().unwrap();
    assert!(
        total_matching > 4,
        "expected > 4 matching entities in fixture, got {total_matching}: {summary_ctx}"
    );
    assert_eq!(summary_ctx["omitted_entity_count"], total_matching - 4);
    let entities = summary_ctx["entities"].as_array().unwrap();
    assert_eq!(entities.len(), 4);
    assert_eq!(
        entities[0]["entity_iri"],
        "urn:grafr:entity:src/lib.rs#seed_hub"
    );
    let kept_iris: Vec<&str> = entities
        .iter()
        .map(|e| e["entity_iri"].as_str().unwrap())
        .collect();
    assert!(
        kept_iris.contains(&"urn:grafr:entity:src/lib.rs#health_endpoint"),
        "expected public Endpoint prioritized in top 4: {kept_iris:?}"
    );
    assert!(
        kept_iris.contains(&"urn:grafr:entity:src/lib.rs#ExportedFacade"),
        "expected public TypeDefinition prioritized in top 4: {kept_iris:?}"
    );
    assert!(
        kept_iris.contains(&"urn:grafr:entity:src/lib.rs#plan_target_fn"),
        "expected active Change Plan target prioritized in top 4: {kept_iris:?}"
    );

    // Summary mode omits verbose signatures/doc details and compacts bindings.
    let seed_ent = &entities[0];
    assert!(
        seed_ent.get("signature").is_none() || seed_ent["signature"] == "",
        "summary mode must omit verbose signature: {seed_ent}"
    );
    assert!(seed_ent.get("doc_summary").is_none());
    assert!(seed_ent.get("start_line").is_none());
    let seed_binding = &seed_ent["semantic_bindings"][0];
    assert!(seed_binding.get("rationale").is_none());
    assert!(
        seed_binding.get("interface_fingerprint").is_none()
            || seed_binding["interface_fingerprint"] == ""
    );

    // 3. Full mode with high budget returns all entities un-truncated with full details.
    let full_ctx = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("get_semantic_context").with_arguments(json_args(
                serde_json::json!({
                    "target": "urn:grafr:entity:src/lib.rs#seed_hub",
                    "hops": 2,
                    "detail_level": "full",
                    "max_entities": 250
                }),
            )),
        )
        .await
        .expect("get_semantic_context full"),
    );
    assert_eq!(full_ctx["detail_level"], "full");
    assert_eq!(full_ctx["truncated"], false);
    assert_eq!(full_ctx["omitted_entity_count"], 0);
    assert_eq!(
        full_ctx["entities"].as_array().unwrap().len() as u64,
        total_matching
    );
    let full_seed = full_ctx["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entity_iri"] == "urn:grafr:entity:src/lib.rs#seed_hub")
        .unwrap();
    assert!(!full_seed["signature"].as_str().unwrap_or("").is_empty());
    assert_eq!(full_seed["doc_summary"], "Seed coordinator function.");
    assert_eq!(
        full_seed["semantic_bindings"][0]["rationale"],
        "Central coordinator function"
    );

    let _ = mcp.cancel().await;
}
