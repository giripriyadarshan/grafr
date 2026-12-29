use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};
use grafr_test_support::{TestWorkspace, WorktreeHandle};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/polyglot_schema_seams")
}

fn copy_dir_recursive(src_root: &Path, current: &Path, repo: &WorktreeHandle) {
    let mut entries: Vec<PathBuf> = fs::read_dir(current)
        .unwrap_or_else(|e| panic!("read fixture dir {}: {e}", current.display()))
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    entries.sort();

    for path in entries {
        if path.is_dir() {
            copy_dir_recursive(src_root, &path, repo);
        } else {
            let rel = path.strip_prefix(src_root).expect("relative fixture path");
            let bytes = fs::read(&path)
                .unwrap_or_else(|e| panic!("read fixture file {}: {e}", path.display()));
            repo.write_file(rel, bytes);
        }
    }
}

fn ask_actual(repo: &WorktreeHandle, where_clause: &str) -> bool {
    let query = format!(
        "PREFIX gr: <https://grafr.dev/ontology/core#>\nASK {{ GRAPH <urn:grafr:graph:actual> {{ {where_clause} }} }}"
    );
    let json = repo
        .run_grafr(&["query", "--json", &query])
        .assert_success()
        .stdout_json();
    json["boolean"]
        .as_bool()
        .expect("SPARQL ASK boolean response")
}

fn assert_resolved_relation(repo: &WorktreeHandle, src: &str, kind: &str, dst: &str) {
    assert!(
        ask_actual(
            repo,
            &format!(
                "?rel a gr:StructuralRelation ; gr:relationSource <{src}> ; gr:relationKind \"{kind}\" ; gr:relationTarget <{dst}> ; gr:resolutionConfidence \"resolved\" ."
            ),
        ),
        "expected Resolved relation ({src} -[{kind}]-> {dst})"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_schema_seams_stitches_ts_openapi_go_proto_java_sql_end_to_end() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    copy_dir_recursive(&fixture_dir(), &fixture_dir(), repo);

    // Seed non-OpenAPI JSON/YAML decoys + relative OpenAPI $ref + well-known google/protobuf import.
    repo.write_file(
        "frontend/tsconfig.json",
        r#"{"compilerOptions":{"target":"ES2022"},"openapi":"3.0.0"}"#,
    );
    repo.write_file(
        "frontend/package-lock.json",
        r#"{"name":"checkout-web","lockfileVersion":3}"#,
    );
    repo.write_file(
        ".github/workflows/ci.yml",
        "name: CI\non: [push]\njobs:\n  test:\n    runs-on: ubuntu-latest\n",
    );
    repo.write_file("config/nested.yaml", "service:\n  openapi: \"3.0.0\"\n");
    repo.write_file(
        "specs/common.yaml",
        "openapi: 3.0.3\ninfo:\n  title: Shared Schemas\n  version: 1.0.0\npaths: {}\ncomponents:\n  schemas:\n    TraceContext:\n      type: object\n",
    );
    repo.write_file(
        "specs/trace.openapi.yaml",
        "openapi: 3.0.3\ninfo:\n  title: Trace API\n  version: 1.0.0\npaths:\n  /api/v1/trace:\n    get:\n      operationId: getTrace\n      responses:\n        '200':\n          description: OK\n          content:\n            application/json:\n              schema:\n                $ref: './common.yaml#/components/schemas/TraceContext'\n",
    );
    repo.write_file(
        "proto/audit.proto",
        "syntax = \"proto3\";\npackage audit.v1;\nimport \"google/protobuf/timestamp.proto\";\nmessage AuditEvent { google.protobuf.Timestamp at = 1; }\n",
    );

    let init_json = repo
        .run_grafr(&["init", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        init_json["index"]["parse_error_modules"].as_u64(),
        Some(0),
        "polyglot_schema_seams fixture must have zero parse errors: {init_json}"
    );

    // 1. Non-misclassification of config/manifest/workflow files as OpenAPI.
    let openapi_mods = repo
        .run_grafr(&[
            "query",
            "--json",
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?p WHERE { GRAPH <urn:grafr:graph:actual> { ?m a gr:Module ; gr:language \"openapi\" ; gr:repoPath ?p . } }",
        ])
        .assert_success()
        .stdout_json();
    let openapi_paths: BTreeSet<String> = openapi_mods["results"]["bindings"]
        .as_array()
        .expect("bindings")
        .iter()
        .filter_map(|r| r["p"]["value"].as_str().map(ToOwned::to_owned))
        .collect();
    assert_eq!(
        openapi_paths,
        BTreeSet::from([
            "specs/common.yaml".to_string(),
            "specs/orders.openapi.yaml".to_string(),
            "specs/trace.openapi.yaml".to_string(),
        ]),
        "only real OpenAPI specs may have language=openapi"
    );
    for non_openapi in [
        "frontend/package.json",
        "billing-service/pom.xml",
        "gateway/go.mod",
        "frontend/tsconfig.json",
    ] {
        assert!(!openapi_paths.contains(non_openapi));
    }

    // 2. `$ref` and `.proto` `import` `dependsOn` (`Resolved`) + no `google/protobuf/*` ExternalSymbol pollution.
    assert_resolved_relation(
        repo,
        module_iri("proto/billing.proto").as_str(),
        "dependsOn",
        module_iri("proto/common.proto").as_str(),
    );
    assert_resolved_relation(
        repo,
        code_entity_iri("proto/billing.proto", "billing.v1.ChargeRequest").as_str(),
        "dependsOn",
        code_entity_iri("proto/common.proto", "common.v1.Money").as_str(),
    );
    assert_resolved_relation(
        repo,
        module_iri("specs/trace.openapi.yaml").as_str(),
        "dependsOn",
        module_iri("specs/common.yaml").as_str(),
    );
    assert_resolved_relation(
        repo,
        code_entity_iri("specs/trace.openapi.yaml", "getTrace").as_str(),
        "dependsOn",
        code_entity_iri("specs/common.yaml", "TraceContext").as_str(),
    );
    let google_ts_ext = external_symbol_iri("protobuf", "google/protobuf/timestamp.proto", None)
        .as_str()
        .to_string();
    assert!(
        !ask_actual(repo, &format!("<{google_ts_ext}> a gr:ExternalSymbol .")),
        "well-known google/protobuf imports must not pollute ExternalSymbol"
    );

    // 3. Full end-to-end schema-stitched chain via `grafr query`:
    //    TS submitOrder -> OpenAPI createOrder -> Go CreateOrder -> Protobuf BillingService::Charge
    //    -> Java BillingServiceImpl::charge -> Java OrderRepository::recordCharge -> SQL orders.
    let ts_submit = code_entity_iri("frontend/src/ordersClient.ts", "submitOrder")
        .as_str()
        .to_string();
    let openapi_create = code_entity_iri("specs/orders.openapi.yaml", "createOrder")
        .as_str()
        .to_string();
    let go_create = code_entity_iri("gateway/main.go", "OrderHandler::CreateOrder")
        .as_str()
        .to_string();
    let proto_charge = code_entity_iri("proto/billing.proto", "billing.v1.BillingService::Charge")
        .as_str()
        .to_string();
    let java_charge = code_entity_iri(
        "billing-service/src/main/java/com/acme/billing/BillingServiceImpl.java",
        "BillingServiceImpl::charge",
    )
    .as_str()
    .to_string();
    let java_repo_record = code_entity_iri(
        "billing-service/src/main/java/com/acme/billing/OrderRepository.java",
        "OrderRepository::recordCharge",
    )
    .as_str()
    .to_string();
    let sql_orders = code_entity_iri("migrations/001_orders.sql", "orders")
        .as_str()
        .to_string();

    for (src, pred, dst) in [
        (&ts_submit, "callsEndpoint", &openapi_create),
        (&ts_submit, "communicatesVia", &openapi_create),
        (&openapi_create, "callsEndpoint", &go_create),
        (&openapi_create, "communicatesVia", &go_create),
        (&go_create, "callsEndpoint", &proto_charge),
        (&go_create, "communicatesVia", &proto_charge),
        (&proto_charge, "callsEndpoint", &java_charge),
        (&proto_charge, "communicatesVia", &java_charge),
        (&java_repo_record, "writesTo", &sql_orders),
        (&java_repo_record, "communicatesVia", &sql_orders),
    ] {
        assert!(
            ask_actual(repo, &format!("<{src}> gr:{pred} <{dst}> .")),
            "expected ({src} gr:{pred} {dst})"
        );
    }
    assert_resolved_relation(repo, &java_charge, "calls", &java_repo_record);

    // 4. Verify end-to-end flow (`get_flow`) and blast radius (`get_impact`) via daemon `/api/v1`.
    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("daemon port") as u16;
    let daemon_meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = daemon_meta["token"].as_str().expect("daemon token");
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();

    // `get_flow` centered on Go `OrderHandler::CreateOrder` with `depth=4` traverses ALL 7 hops!
    let go_create_q = go_create.replace('#', "%23");
    let flow: serde_json::Value = http
        .get(format!(
            "{base}/api/v1/graph/flow?iri={go_create_q}&direction=both&depth=4"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET /api/v1/graph/flow")
        .error_for_status()
        .expect("200 OK on get_flow")
        .json()
        .await
        .expect("parse flow JSON");

    let flow_node_ids: BTreeSet<&str> = flow["nodes"]
        .as_array()
        .expect("flow nodes")
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    for expected in [
        ts_submit.as_str(),
        openapi_create.as_str(),
        go_create.as_str(),
        proto_charge.as_str(),
        java_charge.as_str(),
        java_repo_record.as_str(),
        sql_orders.as_str(),
    ] {
        assert!(
            flow_node_ids.contains(expected),
            "expected {expected} in end-to-end get_flow nodes; got={flow_node_ids:?}"
        );
    }

    // `get_impact` on SQL `orders` table traverses upstream across Java -> Protobuf -> Go -> OpenAPI -> TS!
    let sql_orders_q = sql_orders.replace('#', "%23");
    let impact: serde_json::Value = http
        .get(format!(
            "{base}/api/v1/graph/impact?iri={sql_orders_q}&depth=4"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET /api/v1/graph/impact")
        .error_for_status()
        .expect("200 OK on get_impact")
        .json()
        .await
        .expect("parse impact JSON");

    let affected_mods: BTreeSet<&str> = impact["affected_modules"]
        .as_array()
        .expect("affected_modules")
        .iter()
        .filter_map(|m| m["repo_path"].as_str())
        .collect();
    for expected_mod in [
        "frontend/src/ordersClient.ts",
        "specs/orders.openapi.yaml",
        "gateway/main.go",
        "proto/billing.proto",
        "billing-service/src/main/java/com/acme/billing/BillingServiceImpl.java",
        "billing-service/src/main/java/com/acme/billing/OrderRepository.java",
        "migrations/001_orders.sql",
    ] {
        assert!(
            affected_mods.contains(expected_mod),
            "expected {expected_mod} in get_impact blast radius of SQL orders table; got={affected_mods:?}"
        );
    }
}
