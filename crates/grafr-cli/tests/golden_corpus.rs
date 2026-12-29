use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use grafr_core::adapters::{
    DomainConceptProposal, EnrichmentResponse, SemanticBindingProposal, TokenUsage,
};
use grafr_core::daemon::client::DaemonClient;
use grafr_semantic::backend::SemanticBackend;
use grafr_semantic::enrich::{EnrichOptions, run_enrichment};
use grafr_test_support::{FakeLlmProvider, InMemorySecretStore, TestWorkspace, WorktreeHandle};
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term, Triple};
use oxttl::{TriGParser, TurtleParser};
use rmcp::{
    ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, ContentBlock, JsonObject, ReadResourceRequestParams,
        ResourceContents,
    },
    transport::TokioChildProcess,
};

fn golden_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/polyglot_golden")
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

/// Materializes the curated multi-language golden corpus (`Rust` + `TypeScript/TSX` + `Python` + `SQL`)
/// into `repo`, optionally seeding untracked vendor/build decoy files (`node_modules/`, `target/`, `.venv/`).
fn materialize_polyglot_golden_corpus(repo: &WorktreeHandle, include_vendor_decoys: bool) {
    let fixture_root = golden_fixture_dir();
    assert!(
        fixture_root.is_dir(),
        "expected golden fixture directory at {}",
        fixture_root.display()
    );
    copy_dir_recursive(&fixture_root, &fixture_root, repo);

    if include_vendor_decoys {
        repo.write_file(
            "target/release/build/codegen/leaked_target.rs",
            "pub fn leaked_rust_vendor_symbol() -> bool { true }\n",
        );
        repo.write_file(
            "frontend/node_modules/@tanstack/react-query/index.ts",
            "export function leakedNpmVendorSymbol(): void {}\n",
        );
        repo.write_file(
            "node_modules/axios/index.js",
            "export function leakedRootNodeModule() {}\n",
        );
        repo.write_file(
            "worker/.venv/lib/python3.13/site-packages/celery.py",
            "def leaked_pypi_vendor_symbol():\n    return True\n",
        );
        repo.write_file(
            ".venv/lib/python3.13/site-packages/httpx.py",
            "def leaked_root_venv_symbol():\n    return True\n",
        );
    }
}

fn sparql_rows(repo: &WorktreeHandle, query: &str) -> Vec<BTreeMap<String, String>> {
    let json = repo
        .run_grafr(&["query", "--json", query])
        .assert_success()
        .stdout_json();
    let bindings = json["results"]["bindings"]
        .as_array()
        .expect("SPARQL JSON bindings array");
    bindings
        .iter()
        .map(|row| {
            let obj = row.as_object().expect("SPARQL row object");
            obj.iter()
                .filter_map(|(k, v)| v["value"].as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .collect()
}

fn assert_zero_blank_nodes_in_turtle(path_label: &str, raw: &str) -> Vec<Triple> {
    assert!(
        !raw.contains("_:"),
        "{path_label} must not contain anonymous blank identifier syntax '_:'\n{raw}"
    );
    assert!(
        !raw.contains("<<<<<<<") && !raw.contains("=======") && !raw.contains(">>>>>>>"),
        "{path_label} must not contain raw Git conflict markers\n{raw}"
    );
    let mut triples = Vec::new();
    for item in TurtleParser::new().for_slice(raw.as_bytes()) {
        let triple =
            item.unwrap_or_else(|err| panic!("{path_label} failed Turtle parse: {err}\n{raw}"));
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

fn assert_zero_blank_nodes_in_trig(path_label: &str, raw: &str) -> Vec<Quad> {
    assert!(
        !raw.contains("_:"),
        "{path_label} must not contain anonymous blank identifier syntax '_:'\n{raw}"
    );
    assert!(
        !raw.contains("<<<<<<<") && !raw.contains("=======") && !raw.contains(">>>>>>>"),
        "{path_label} must not contain raw Git conflict markers\n{raw}"
    );
    let mut quads = Vec::new();
    for item in TriGParser::new().for_slice(raw.as_bytes()) {
        let quad =
            item.unwrap_or_else(|err| panic!("{path_label} failed TriG parse: {err}\n{raw}"));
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

/// Scans every `.ttl` and `.trig` artifact recursively inside `.grafr/` and asserts zero anonymous
/// RDF blank identifiers exist anywhere on disk.
fn assert_all_grafr_rdf_files_zero_blank_nodes(grafr_dir: &Path) {
    fn walk_rdf(dir: &Path) {
        if !dir.is_dir() {
            return;
        }
        for entry in fs::read_dir(dir).expect("read .grafr directory") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                if path.file_name().and_then(|n| n.to_str()) == Some("db") {
                    continue;
                }
                walk_rdf(&path);
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
                && matches!(ext, "ttl" | "trig")
            {
                let label = path.display().to_string();
                let raw = fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("read RDF file {label}: {e}"));
                match ext {
                    "ttl" => {
                        let _ = assert_zero_blank_nodes_in_turtle(&label, &raw);
                    }
                    "trig" => {
                        let _ = assert_zero_blank_nodes_in_trig(&label, &raw);
                    }
                    _ => {}
                }
            }
        }
    }
    walk_rdf(grafr_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn polyglot_golden_corpus_verifies_resolution_precision_external_symbols_roles_and_cross_language_contracts()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    materialize_polyglot_golden_corpus(repo, true);

    // 1. Initialize via `grafr init --json`, add a custom `.grafr/queries/*.rq` role override, and re-index.
    let init_json = repo
        .run_grafr(&["init", "--json"])
        .assert_success()
        .stdout_json();
    assert!(
        init_json["index"]["files_indexed"].as_u64().unwrap_or(0) >= 18,
        "expected all polyglot golden corpus files indexed, got: {init_json}"
    );
    assert_eq!(
        init_json["index"]["parse_error_modules"].as_u64(),
        Some(0),
        "curated polyglot golden corpus must contain zero parse errors"
    );

    let ontology_baseline = repo.read_file(".grafr/ontology.ttl");
    repo.write_file(
        ".grafr/queries/compliance_journal_role.rq",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT {
            GRAPH <urn:grafr:graph:actual> {
                ?entity gr:hasRole gr:Repository .
            }
        }
        WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?entity a gr:Callable ;
                        gr:qualifiedName "InHouseAuditJournal::append_compliance_frame" .
            }
        }
        "#,
    );
    repo.run_grafr(&["index"]).assert_success();
    assert_eq!(
        repo.read_file(".grafr/ontology.ttl"),
        ontology_baseline,
        "Tier-2 materialization and custom query overrides must never mutate closed ontology.ttl"
    );
    assert_all_grafr_rdf_files_zero_blank_nodes(&repo.grafr_dir());

    // 2. Verify zero vendor/build traversal (`node_modules/`, `target/`, `.venv/`).
    let module_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?path WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?m a gr:Module ;
                   gr:repoPath ?path .
            }
        }
        "#,
    );
    let indexed_paths: BTreeSet<String> =
        module_rows.into_iter().map(|r| r["path"].clone()).collect();
    for path in &indexed_paths {
        assert!(
            !path.contains("node_modules/")
                && !path.starts_with("target/")
                && !path.contains(".venv/"),
            "vendor or build artifact leaked into graph:actual: {path}"
        );
    }
    for expected_path in [
        "Cargo.toml",
        "src/routes.rs",
        "src/billing.rs",
        "src/repository.rs",
        "src/events.rs",
        "src/audit.rs",
        "frontend/package.json",
        "frontend/src/api/ordersClient.ts",
        "frontend/src/components/OrderPanel.tsx",
        "worker/pyproject.toml",
        "worker/models.py",
        "worker/reconciler.py",
        "worker/tasks.py",
        "migrations/001_init.sql",
    ] {
        assert!(
            indexed_paths.contains(expected_path),
            "missing expected golden module {expected_path} in {indexed_paths:?}"
        );
    }

    // 3. Verify cross-file `Resolved` vs `Heuristic` ResolutionConfidence across Rust, TypeScript/TSX, and Python.
    let rel_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?src ?kind ?dst ?conf WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?rel a gr:StructuralRelation ;
                     gr:relationSource ?src ;
                     gr:relationKind ?kind ;
                     gr:relationTarget ?dst ;
                     gr:resolutionConfidence ?conf .
            }
        }
        "#,
    );
    let find_conf = |src: &str, kind: &str, dst: &str| -> Option<String> {
        rel_rows
            .iter()
            .find(|r| r["src"] == src && r["kind"] == kind && r["dst"] == dst)
            .map(|r| r["conf"].clone())
    };

    // Statically bound cross-file `Resolved` calls & module dependencies:
    for (src, kind, dst) in [
        // Rust `use` / `mod` + typed parameter method resolution
        (
            "urn:grafr:entity:src/routes.rs",
            "dependsOn",
            "urn:grafr:entity:src/billing.rs",
        ),
        (
            "urn:grafr:entity:src/routes.rs#get_order_handler",
            "calls",
            "urn:grafr:entity:src/billing.rs#BillingService::load_order_detail",
        ),
        (
            "urn:grafr:entity:src/routes.rs#post_refund_handler",
            "calls",
            "urn:grafr:entity:src/billing.rs#BillingService::process_refund",
        ),
        (
            "urn:grafr:entity:src/billing.rs#BillingService::load_order_detail",
            "calls",
            "urn:grafr:entity:src/repository.rs#OrderRepository::find_order",
        ),
        (
            "urn:grafr:entity:src/billing.rs#BillingService::process_refund",
            "calls",
            "urn:grafr:entity:src/legacy_refunds.rs#authorize_legacy_refund",
        ),
        (
            "urn:grafr:entity:src/billing.rs#BillingService::process_refund",
            "calls",
            "urn:grafr:entity:src/repository.rs#OrderRepository::insert_refund",
        ),
        (
            "urn:grafr:entity:src/billing.rs#BillingService::process_refund",
            "calls",
            "urn:grafr:entity:src/events.rs#publish_refund_created",
        ),
        // TypeScript / TSX ES `import`
        (
            "urn:grafr:entity:frontend/src/components/OrderPanel.tsx",
            "dependsOn",
            "urn:grafr:entity:frontend/src/api/ordersClient.ts",
        ),
        (
            "urn:grafr:entity:frontend/src/components/OrderPanel.tsx#OrderPanel",
            "calls",
            "urn:grafr:entity:frontend/src/api/ordersClient.ts#fetchOrderById",
        ),
        (
            "urn:grafr:entity:frontend/src/components/OrderPanel.tsx#OrderPanel",
            "calls",
            "urn:grafr:entity:frontend/src/api/ordersClient.ts#requestOrderRefund",
        ),
        // Python `from ... import ...`
        (
            "urn:grafr:entity:worker/tasks.py",
            "dependsOn",
            "urn:grafr:entity:worker/reconciler.py",
        ),
        (
            "urn:grafr:entity:worker/tasks.py#handle_refund_created",
            "calls",
            "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement",
        ),
        (
            "urn:grafr:entity:worker/reconciler.py",
            "dependsOn",
            "urn:grafr:entity:worker/models.py",
        ),
        (
            "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement",
            "dependsOn",
            "urn:grafr:entity:worker/models.py#RefundEventPayload",
        ),
    ] {
        assert_eq!(
            find_conf(src, kind, dst).as_deref(),
            Some("resolved"),
            "expected ({src} -{kind}-> {dst}) to have resolutionConfidence 'resolved'"
        );
    }

    // Unbound receiver method calls across Rust, TypeScript, and Python -> strictly `"heuristic"`:
    for (src, dst) in [
        (
            "urn:grafr:entity:src/billing.rs#BillingService::load_order_detail",
            "urn:grafr:entity:src/audit.rs#AuditSink::record_audit_trace",
        ),
        (
            "urn:grafr:entity:frontend/src/api/ordersClient.ts#fetchOrderById",
            "urn:grafr:entity:frontend/src/telemetry.ts#BrowserTelemetry::trackClientLatency",
        ),
        (
            "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement",
            "urn:grafr:entity:worker/metrics.py#WorkerLagRecorder::record_worker_lag",
        ),
    ] {
        assert_eq!(
            find_conf(src, "calls", dst).as_deref(),
            Some("heuristic"),
            "expected unbound receiver call ({src} -> {dst}) to be 'heuristic'"
        );
        // Heuristic guesses must NOT materialize direct `gr:calls` triples used by SHACL gates!
        let direct_call_ask = repo
            .run_grafr(&[
                "query",
                "--json",
                &format!(
                    "PREFIX gr: <https://grafr.dev/ontology/core#> ASK {{ GRAPH <urn:grafr:graph:actual> {{ <{src}> gr:calls <{dst}> }} }}"
                ),
            ])
            .assert_success()
            .stdout_json();
        assert_eq!(
            direct_call_ask["boolean"], false,
            "heuristic edge ({src} -> {dst}) must not pollute direct gr:calls triples"
        );
    }

    // 4. Verify deterministic ExternalSymbol minting across Cargo, npm, and PyPI.
    let ext_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?ext WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?ext a gr:ExternalSymbol .
            }
        }
        "#,
    );
    let ext_iris: BTreeSet<String> = ext_rows.into_iter().map(|r| r["ext"].clone()).collect();
    for expected_ext in [
        "urn:grafr:ext:cargo:axum",
        "urn:grafr:ext:cargo:axum#Json",
        "urn:grafr:ext:cargo:axum#Router",
        "urn:grafr:ext:cargo:sqlx",
        "urn:grafr:ext:cargo:sqlx#PgPool",
        "urn:grafr:ext:cargo:sqlx#query",
        "urn:grafr:ext:cargo:serde",
        "urn:grafr:ext:cargo:serde#Serialize",
        "urn:grafr:ext:cargo:rdkafka",
        "urn:grafr:ext:cargo:rdkafka#FutureProducer",
        "urn:grafr:ext:npm:@tanstack/react-query",
        "urn:grafr:ext:npm:@tanstack/react-query#useQuery",
        "urn:grafr:ext:npm:react",
        "urn:grafr:ext:npm:react#useState",
        "urn:grafr:ext:npm:axios",
        "urn:grafr:ext:npm:axios#post",
        "urn:grafr:ext:pypi:pydantic",
        "urn:grafr:ext:pypi:pydantic#BaseModel",
        "urn:grafr:ext:pypi:celery",
        "urn:grafr:ext:pypi:celery#shared_task",
        "urn:grafr:ext:pypi:httpx",
        "urn:grafr:ext:pypi:httpx#get",
    ] {
        assert!(
            ext_iris.contains(expected_ext),
            "missing expected ExternalSymbol {expected_ext}; actual={ext_iris:?}"
        );
    }

    // 5. Verify Tier-2 ArchitecturalRole materialization (including custom `.grafr/queries/*.rq` override) & SQL DataStores.
    let role_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?entity ?role WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?entity gr:hasRole ?role .
            }
        }
        "#,
    );
    let mut roles_by_entity: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in role_rows {
        roles_by_entity
            .entry(row["entity"].clone())
            .or_default()
            .insert(row["role"].clone());
    }
    let assert_role = |entity: &str, role_local: &str| {
        let role_iri = format!("https://grafr.dev/ontology/core#{role_local}");
        let got = roles_by_entity.get(entity).cloned().unwrap_or_default();
        assert!(
            got.contains(&role_iri),
            "expected {entity} to materialize gr:hasRole gr:{role_local}; got={got:?}"
        );
    };

    assert_role(
        "urn:grafr:entity:src/routes.rs#get_order_handler",
        "HttpHandler",
    );
    assert_role(
        "urn:grafr:entity:src/routes.rs#post_refund_handler",
        "HttpHandler",
    );
    assert_role(
        "urn:grafr:entity:src/repository.rs#OrderRepository",
        "Repository",
    );
    assert_role(
        "urn:grafr:entity:src/repository.rs#OrderRepository::find_order",
        "Repository",
    );
    assert_role(
        "urn:grafr:entity:src/repository.rs#OrderRepository::insert_refund",
        "Repository",
    );
    assert_role(
        "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement",
        "Repository",
    );
    assert_role(
        "urn:grafr:entity:src/events.rs#publish_refund_created",
        "EventPublisher",
    );
    assert_role(
        "urn:grafr:entity:worker/tasks.py#handle_refund_created",
        "EventConsumer",
    );
    assert_role(
        "urn:grafr:entity:src/audit.rs#InHouseAuditJournal::append_compliance_frame",
        "Repository",
    );

    let datastores_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:migrations/001_init.sql#orders> a gr:DataStore .
                    <urn:grafr:entity:migrations/001_init.sql#refunds> a gr:DataStore .
                    <urn:grafr:entity:migrations/001_init.sql#audit_events> a gr:DataStore .
                    <urn:grafr:entity:src/routes.rs#get_order_handler> a gr:Endpoint .
                    <urn:grafr:entity:src/routes.rs#post_refund_handler> a gr:Endpoint .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(datastores_ask["boolean"], true);

    // 6. Verify cross-language HTTP route template, event schema, and SQL table ContractLinks (`gr:communicatesVia`).
    let link_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?src ?dst WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?src gr:communicatesVia ?dst .
            }
        }
        "#,
    );
    let links: BTreeSet<(String, String)> = link_rows
        .into_iter()
        .map(|r| (r["src"].clone(), r["dst"].clone()))
        .collect();

    for (src, dst) in [
        // TypeScript frontend -> Rust HTTP backend (`GET /api/orders/{param}` & `POST /api/refunds`)
        (
            "urn:grafr:entity:frontend/src/api/ordersClient.ts#fetchOrderById",
            "urn:grafr:entity:src/routes.rs#get_order_handler",
        ),
        (
            "urn:grafr:entity:frontend/src/api/ordersClient.ts#requestOrderRefund",
            "urn:grafr:entity:src/routes.rs#post_refund_handler",
        ),
        // Python worker -> Rust HTTP backend (`GET /api/orders/{param}`)
        (
            "urn:grafr:entity:worker/tasks.py#handle_refund_created",
            "urn:grafr:entity:src/routes.rs#get_order_handler",
        ),
        // Rust event publisher -> Python Celery consumer (`events.refunds.created`)
        (
            "urn:grafr:entity:src/events.rs#publish_refund_created",
            "urn:grafr:entity:worker/tasks.py#handle_refund_created",
        ),
        // Rust repository <-> SQL DataStores (`orders`, `refunds`, `audit_events`)
        (
            "urn:grafr:entity:src/repository.rs#OrderRepository::find_order",
            "urn:grafr:entity:migrations/001_init.sql#orders",
        ),
        (
            "urn:grafr:entity:src/repository.rs#OrderRepository::insert_refund",
            "urn:grafr:entity:migrations/001_init.sql#refunds",
        ),
        (
            "urn:grafr:entity:src/repository.rs#OrderRepository::insert_audit_event",
            "urn:grafr:entity:migrations/001_init.sql#audit_events",
        ),
        // Python worker <-> SQL DataStores & cross-language Rust writer -> Python reader
        (
            "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement",
            "urn:grafr:entity:migrations/001_init.sql#orders",
        ),
        (
            "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement",
            "urn:grafr:entity:migrations/001_init.sql#refunds",
        ),
        (
            "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement",
            "urn:grafr:entity:migrations/001_init.sql#audit_events",
        ),
        (
            "urn:grafr:entity:src/repository.rs#OrderRepository::insert_refund",
            "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement",
        ),
    ] {
        assert!(
            links.contains(&(src.to_string(), dst.to_string())),
            "missing expected cross-language ContractLink ({src} gr:communicatesVia {dst}); actual={links:?}"
        );
    }

    // Distinct HTTP routes must never cross-link (`fetchOrderById` must NOT link to `post_refund_handler`).
    assert!(
        !links.contains(&(
            "urn:grafr:entity:frontend/src/api/ordersClient.ts#fetchOrderById".to_string(),
            "urn:grafr:entity:src/routes.rs#post_refund_handler".to_string(),
        )),
        "distinct HTTP routes must not cross-link"
    );

    // 7. Verify via REST Control-Plane endpoints (`/api/v1/graph/hierarchy` & `/api/v1/graph/neighborhood`).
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

    // L1 Role lens surfaces HttpHandler, Repository, EventPublisher, EventConsumer clusters (< 150 items)
    let role_l1: serde_json::Value = http
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=domain&lens=role"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET hierarchy L1 role lens")
        .error_for_status()
        .expect("200 OK on L1 role lens")
        .json()
        .await
        .expect("parse L1 role JSON");
    let role_nodes = role_l1["nodes"].as_array().expect("role L1 nodes");
    let role_edges = role_l1["edges"].as_array().expect("role L1 edges");
    assert!(role_nodes.len() + role_edges.len() < 150);
    let role_node_ids: Vec<&str> = role_nodes.iter().filter_map(|n| n["id"].as_str()).collect();
    for expected_role in [
        "HttpHandler",
        "Repository",
        "EventPublisher",
        "EventConsumer",
    ] {
        assert!(
            role_node_ids.iter().any(|id| id.contains(expected_role)),
            "expected {expected_role} cluster in L1 role lens, got {role_node_ids:?}"
        );
    }

    // L3 Symbol drill-down on `src/billing.rs`: hides heuristic `record_audit_trace` by default, reveals when `include_heuristic=true`!
    let l3_resolved: serde_json::Value = http
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=symbol&parent=urn:grafr:entity:src/billing.rs"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !l3_resolved["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["confidence"] == "heuristic"),
        "L3 hierarchy must omit heuristic edges when include_heuristic=false"
    );

    let l3_heuristic: serde_json::Value = http
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=symbol&parent=urn:grafr:entity:src/billing.rs&include_heuristic=true"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        l3_heuristic["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["confidence"] == "heuristic"
                && e["target"] == "urn:grafr:entity:src/audit.rs#AuditSink::record_audit_trace"),
        "L3 hierarchy with include_heuristic=true must surface AuditSink::record_audit_trace"
    );

    // 2-hop Neighborhood around `src/routes.rs#get_order_handler` traverses cross-language ContractLinks
    // upstream to TypeScript (`OrderPanel.tsx#OrderPanel` -> `ordersClient.ts#fetchOrderById`) AND Python (`tasks.py#handle_refund_created`),
    // plus downstream Rust `BillingService::load_order_detail` -> `OrderRepository::find_order`!
    let neighborhood: serde_json::Value = http
        .get(format!(
            "{base}/api/v1/graph/neighborhood?uri=urn:grafr:entity:src/routes.rs%23get_order_handler&depth=2"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET /api/v1/graph/neighborhood")
        .error_for_status()
        .expect("200 OK on neighborhood")
        .json()
        .await
        .expect("parse neighborhood JSON");
    let neigh_iris: BTreeSet<&str> = neighborhood["entities"]
        .as_array()
        .expect("neighborhood entities")
        .iter()
        .filter_map(|e| e["entity_iri"].as_str())
        .collect();
    for expected_neighbor in [
        "urn:grafr:entity:src/routes.rs#get_order_handler",
        "urn:grafr:entity:frontend/src/api/ordersClient.ts#fetchOrderById",
        "urn:grafr:entity:frontend/src/components/OrderPanel.tsx#OrderPanel",
        "urn:grafr:entity:worker/tasks.py#handle_refund_created",
        "urn:grafr:entity:src/billing.rs#BillingService::load_order_detail",
        "urn:grafr:entity:src/repository.rs#OrderRepository::find_order",
    ] {
        assert!(
            neigh_iris.contains(expected_neighbor),
            "expected {expected_neighbor} in 2-hop polyglot neighborhood, got {neigh_iris:?}"
        );
    }
    assert!(
        neighborhood["contract_links"]
            .as_array()
            .expect("contract_links")
            .len()
            >= 2,
        "expected cross-language HTTP ContractLinks in neighborhood response"
    );
}

fn extract_mcp_tool_json(res: &CallToolResult) -> serde_json::Value {
    let text = res
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected text ContentBlock in CallToolResult, got {res:?}"));
    assert_ne!(
        res.is_error,
        Some(true),
        "expected MCP tool success, got error: {text}"
    );
    serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("failed to parse MCP tool output as JSON ({err}):\n{text}"))
}

fn mcp_json_args(val: serde_json::Value) -> JsonObject {
    match val {
        serde_json::Value::Object(map) => map,
        other => panic!("expected JSON object args, got {other}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn polyglot_golden_end_to_end_architectural_lifecycle_regression() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let trust_ledger = ws.non_git_dir().join("golden-trust-ledger.json");
    let trust_str = trust_ledger.to_str().expect("utf8 trust path");
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_TRUST_STORE_PATH", trust_str);

    materialize_polyglot_golden_corpus(&repo, false);
    repo.run_grafr(&["init"]).assert_success();
    let ontology_immutable_baseline = repo.read_file(".grafr/ontology.ttl");

    // =========================================================================
    // Stage 1: Induce & curate SKOS DomainConcepts and SemanticBindings across
    // Rust (`src/`), TypeScript (`frontend/`), and Python (`worker/`) shards.
    // =========================================================================
    let dry_run_est = repo
        .run_grafr(&[
            "enrich",
            "--provider",
            "openai",
            "--model",
            "gpt-4o-mini",
            "--dry-run",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(dry_run_est["dry_run"], true);
    assert!(
        dry_run_est["usage"]["total_tokens"].as_u64().unwrap_or(0) > 0
            && dry_run_est["estimated_cost_usd"].as_f64().unwrap_or(0.0) > 0.0,
        "expected upfront token & cost estimate on golden corpus: {dry_run_est}"
    );

    let daemon_client = DaemonClient::for_worktree(repo.path());
    let sem_backend = SemanticBackend::Daemon {
        client: &daemon_client,
        daemon_exe: ws.grafr_bin(),
    };
    let secret_store = InMemorySecretStore::new();
    let fake_llm =
        FakeLlmProvider::new("fake-offline", "golden-domain-inducer-v1").with_fixed_response(
            EnrichmentResponse {
                proposed_concepts: vec![
                    DomainConceptProposal {
                        slug: "order-fulfillment".to_string(),
                        pref_label: "Order Fulfillment".to_string(),
                        alt_labels: vec!["Order Retrieval".to_string()],
                        broader_slugs: vec![],
                        definition: Some(
                            "Customer order lookup and storefront display.".to_string(),
                        ),
                    },
                    DomainConceptProposal {
                        slug: "refund-settlement".to_string(),
                        pref_label: "Refund Settlement".to_string(),
                        alt_labels: vec!["Returns".to_string()],
                        broader_slugs: vec!["order-fulfillment".to_string()],
                        definition: Some(
                            "End-to-end refund authorization, persistence, and worker settlement."
                                .to_string(),
                        ),
                    },
                    DomainConceptProposal {
                        slug: "compliance-auditing".to_string(),
                        pref_label: "Compliance Auditing".to_string(),
                        alt_labels: vec!["Audit Trail".to_string()],
                        broader_slugs: vec![],
                        definition: Some("Immutable compliance journal recording.".to_string()),
                    },
                ],
                proposed_bindings: vec![
                // Rust `src/` shard
                SemanticBindingProposal {
                    subject_entity_iri: "urn:grafr:entity:src/routes.rs#get_order_handler"
                        .to_string(),
                    concept_slug: "order-fulfillment".to_string(),
                    rationale: Some("HTTP GET order endpoint.".to_string()),
                },
                SemanticBindingProposal {
                    subject_entity_iri: "urn:grafr:entity:src/routes.rs#post_refund_handler"
                        .to_string(),
                    concept_slug: "refund-settlement".to_string(),
                    rationale: Some("HTTP POST refund endpoint.".to_string()),
                },
                SemanticBindingProposal {
                    subject_entity_iri:
                        "urn:grafr:entity:src/billing.rs#BillingService::process_refund"
                            .to_string(),
                    concept_slug: "refund-settlement".to_string(),
                    rationale: Some("Core Rust refund workflow.".to_string()),
                },
                SemanticBindingProposal {
                    subject_entity_iri:
                        "urn:grafr:entity:src/audit.rs#InHouseAuditJournal::append_compliance_frame"
                            .to_string(),
                    concept_slug: "compliance-auditing".to_string(),
                    rationale: Some("Compliance audit journal writer.".to_string()),
                },
                // TypeScript / TSX `frontend/` shard
                SemanticBindingProposal {
                    subject_entity_iri:
                        "urn:grafr:entity:frontend/src/api/ordersClient.ts#fetchOrderById"
                            .to_string(),
                    concept_slug: "order-fulfillment".to_string(),
                    rationale: Some("Frontend HTTP order client.".to_string()),
                },
                SemanticBindingProposal {
                    subject_entity_iri:
                        "urn:grafr:entity:frontend/src/components/OrderPanel.tsx#OrderPanel"
                            .to_string(),
                    concept_slug: "order-fulfillment".to_string(),
                    rationale: Some("TSX order view & refund trigger.".to_string()),
                },
                // Python `worker/` shard
                SemanticBindingProposal {
                    subject_entity_iri: "urn:grafr:entity:worker/tasks.py#handle_refund_created"
                        .to_string(),
                    concept_slug: "refund-settlement".to_string(),
                    rationale: Some("Celery refund event consumer.".to_string()),
                },
                SemanticBindingProposal {
                    subject_entity_iri:
                        "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement"
                            .to_string(),
                    concept_slug: "refund-settlement".to_string(),
                    rationale: Some("Python SQL settlement reconciler.".to_string()),
                },
            ],
                usage: TokenUsage {
                    input_tokens: 960,
                    output_tokens: 340,
                },
            },
        );

    let enrich_report = run_enrichment(
        repo.path(),
        &sem_backend,
        &EnrichOptions::default(),
        &secret_store,
        Some(&fake_llm),
    )
    .await
    .expect("induce domain concepts and bindings via FakeLlmProvider");
    assert_eq!(enrich_report.proposed_concepts_written, 3);
    assert_eq!(enrich_report.proposed_bindings_written, 8);

    // Verify top-level directory sharding across Rust (`src.trig`), TypeScript (`frontend.trig`), and Python (`worker.trig`)!
    for shard in [
        ".grafr/semantic/src.trig",
        ".grafr/semantic/frontend.trig",
        ".grafr/semantic/worker.trig",
    ] {
        assert!(
            repo.path().join(shard).is_file(),
            "expected directory-sharded semantic file {shard} to exist"
        );
        let raw = repo.read_file(shard);
        assert!(raw.contains("\"inferred\""));
    }
    assert_all_grafr_rdf_files_zero_blank_nodes(&repo.grafr_dir());

    // Promote all induced concepts & bindings from `inferred` -> `curated` via CLI.
    let promote_all = repo
        .run_grafr(&["curate", "promote", "--all", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        promote_all["promoted_concepts"].as_array().unwrap().len(),
        3
    );
    assert_eq!(
        promote_all["promoted_bindings"].as_array().unwrap().len(),
        8
    );
    assert_all_grafr_rdf_files_zero_blank_nodes(&repo.grafr_dir());

    // Re-running enrichment must strictly protect all Curated concepts and bindings from overwrite.
    let overwrite_attempt = FakeLlmProvider::new("fake-offline", "overwrite-probe")
        .with_fixed_response(EnrichmentResponse {
            proposed_concepts: vec![DomainConceptProposal {
                slug: "refund-settlement".to_string(),
                pref_label: "MUTATED BY LLM".to_string(),
                alt_labels: vec![],
                broader_slugs: vec![],
                definition: Some("Attempted overwrite".to_string()),
            }],
            proposed_bindings: vec![SemanticBindingProposal {
                subject_entity_iri:
                    "urn:grafr:entity:src/billing.rs#BillingService::process_refund".to_string(),
                concept_slug: "order-fulfillment".to_string(),
                rationale: Some("Attempted binding overwrite".to_string()),
            }],
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 40,
            },
        });
    let guarded_report = run_enrichment(
        repo.path(),
        &sem_backend,
        &EnrichOptions::default(),
        &secret_store,
        Some(&overwrite_attempt),
    )
    .await
    .expect("run guarded enrichment");
    assert_eq!(guarded_report.skipped_curated_concepts, 1);
    assert_eq!(guarded_report.skipped_curated_bindings, 1);

    repo.git_commit_all("chore: baseline polyglot golden corpus with curated domain semantics");

    // =========================================================================
    // Stage 2: Internal function-body edit -> zero InterfaceFingerprint change,
    // zero SemanticDrift, and zero `git diff` in `.grafr/semantic/*.trig`.
    // =========================================================================
    let process_refund_iri = "urn:grafr:entity:src/billing.rs#BillingService::process_refund";
    let baseline_fp_rows = sparql_rows(
        &repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?fp ?body ?drift WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{process_refund_iri}> gr:interfaceFingerprint ?fp ;
                        gr:bodyDigest ?body .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    ?b a gr:SemanticBinding ;
                       gr:subjectEntity <{process_refund_iri}> ;
                       gr:driftState ?drift .
                }}
            }}
            "#
        ),
    );
    assert_eq!(baseline_fp_rows.len(), 1);
    let baseline_fp = baseline_fp_rows[0]["fp"].clone();
    let baseline_body = baseline_fp_rows[0]["body"].clone();
    assert_eq!(baseline_fp_rows[0]["drift"], "verified");

    // Refactor internal implementation body of `process_refund` without altering public signature or Resolved outbound relations.
    repo.write_file(
        "src/billing.rs",
        r#"use crate::events::publish_refund_created;
use crate::legacy_refunds::authorize_legacy_refund;
use crate::repository::{OrderRepository, OrderRow};
use rdkafka::producer::FutureProducer;

pub struct BillingService;

impl BillingService {
    pub async fn load_order_detail<A>(
        repo: &OrderRepository,
        order_id: &str,
        tracer: &A,
    ) -> Option<OrderRow> {
        tracer.record_audit_trace(order_id);
        repo.find_order(order_id).await
    }

    pub async fn process_refund(
        repo: &OrderRepository,
        producer: &FutureProducer,
        order_id: &str,
        amount_cents: i64,
    ) -> bool {
        // Internal-only guard & normalization refactor (public contract unchanged)
        let normalized_id = order_id.trim();
        let clamped_cents = amount_cents.clamp(0, 10_000_000);
        if clamped_cents == 0 || !authorize_legacy_refund(normalized_id, clamped_cents) {
            return false;
        }
        let persisted = repo
            .insert_refund(normalized_id, clamped_cents, "customer_request_v2")
            .await;
        if persisted {
            let _ = repo
                .insert_audit_event(normalized_id, "refund_issued")
                .await;
            let _ = publish_refund_created(producer, normalized_id).await;
        }
        persisted
    }
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();

    let after_body_rows = sparql_rows(
        &repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?fp ?body ?drift WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{process_refund_iri}> gr:interfaceFingerprint ?fp ;
                        gr:bodyDigest ?body .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    ?b a gr:SemanticBinding ;
                       gr:subjectEntity <{process_refund_iri}> ;
                       gr:driftState ?drift .
                }}
            }}
            "#
        ),
    );
    assert_eq!(
        after_body_rows[0]["fp"], baseline_fp,
        "internal body edit must not alter InterfaceFingerprint"
    );
    assert_ne!(
        after_body_rows[0]["body"], baseline_body,
        "local bodyDigest must update on internal body edit"
    );
    assert_eq!(after_body_rows[0]["drift"], "verified");
    repo.git(&["diff", "--exit-code", ".grafr/semantic"])
        .assert_success();
    repo.git_commit_all("refactor: internal body guard in BillingService::process_refund");

    // =========================================================================
    // Stage 3: Change public function signature -> verify `drifted` SemanticDrift
    // -> promote/re-curate to restore `"verified"`.
    // =========================================================================
    repo.write_file(
        "src/billing.rs",
        r#"use crate::events::publish_refund_created;
use crate::legacy_refunds::authorize_legacy_refund;
use crate::repository::{OrderRepository, OrderRow};
use rdkafka::producer::FutureProducer;

pub struct BillingService;

impl BillingService {
    pub async fn load_order_detail<A>(
        repo: &OrderRepository,
        order_id: &str,
        tracer: &A,
    ) -> Option<OrderRow> {
        tracer.record_audit_trace(order_id);
        repo.find_order(order_id).await
    }

    pub async fn process_refund(
        repo: &OrderRepository,
        producer: &FutureProducer,
        order_id: &str,
        amount_cents: i64,
        reason_code: &str,
    ) -> bool {
        if !authorize_legacy_refund(order_id, amount_cents) {
            return false;
        }
        let persisted = repo.insert_refund(order_id, amount_cents, reason_code).await;
        if persisted {
            let _ = repo.insert_audit_event(order_id, "refund_issued").await;
            let _ = publish_refund_created(producer, order_id).await;
        }
        persisted
    }
}
"#,
    );
    repo.write_file(
        "src/routes.rs",
        r#"use axum::{
    Json, Router,
    routing::{get, post},
};
use rdkafka::producer::FutureProducer;

use crate::billing::BillingService;
use crate::repository::{OrderRepository, OrderRow};

pub async fn get_order_handler<A>(
    repo: &OrderRepository,
    order_id: &str,
    tracer: &A,
) -> Json<Option<OrderRow>> {
    Json(BillingService::load_order_detail(repo, order_id, tracer).await)
}

pub async fn post_refund_handler(
    repo: &OrderRepository,
    producer: &FutureProducer,
    order_id: &str,
    amount_cents: i64,
) -> Json<bool> {
    Json(
        BillingService::process_refund(repo, producer, order_id, amount_cents, "customer_request")
            .await,
    )
}

pub fn build_api_router() -> Router {
    Router::new()
        .route("/api/orders/:id", get(get_order_handler))
        .route("/api/refunds", post(post_refund_handler))
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();

    let drifted_rows = sparql_rows(
        &repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?actualFp ?boundFp ?drift WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{process_refund_iri}> gr:interfaceFingerprint ?actualFp .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    ?b a gr:SemanticBinding ;
                       gr:subjectEntity <{process_refund_iri}> ;
                       gr:interfaceFingerprint ?boundFp ;
                       gr:driftState ?drift .
                }}
            }}
            "#
        ),
    );
    assert_ne!(drifted_rows[0]["actualFp"], baseline_fp);
    assert_eq!(drifted_rows[0]["boundFp"], baseline_fp);
    assert_eq!(drifted_rows[0]["drift"], "drifted");
    assert_all_grafr_rdf_files_zero_blank_nodes(&repo.grafr_dir());

    // Re-curate `BillingService::process_refund` via `grafr curate promote` -> restores `"verified"`.
    repo.run_grafr(&["curate", "promote", process_refund_iri, "--json"])
        .assert_success();
    let recurated_rows = sparql_rows(
        &repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?actualFp ?boundFp ?state ?drift WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{process_refund_iri}> gr:interfaceFingerprint ?actualFp .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    ?b a gr:SemanticBinding ;
                       gr:subjectEntity <{process_refund_iri}> ;
                       gr:interfaceFingerprint ?boundFp ;
                       gr:curationState ?state ;
                       gr:driftState ?drift .
                }}
            }}
            "#
        ),
    );
    assert_eq!(recurated_rows[0]["state"], "curated");
    assert_eq!(recurated_rows[0]["drift"], "verified");
    assert_eq!(recurated_rows[0]["boundFp"], recurated_rows[0]["actualFp"]);
    repo.git_commit_all("feat: add reason_code parameter to process_refund and re-curate binding");

    // =========================================================================
    // Stage 4: `git mv` source file across top-level directories (`src/audit.rs`
    // -> `compliance/audit_journal.rs`) -> verify automatic SemanticBinding IRI
    // and shard relocation (`.grafr/semantic/compliance.trig`) without orphaning!
    // =========================================================================
    fs::create_dir_all(repo.path().join("compliance")).expect("create compliance dir");
    repo.git(&["mv", "src/audit.rs", "compliance/audit_journal.rs"])
        .assert_success();
    repo.write_file(
        "src/lib.rs",
        "pub mod billing;\npub mod events;\npub mod legacy_refunds;\npub mod repository;\npub mod routes;\n",
    );
    repo.run_grafr(&["index"]).assert_success();

    assert!(
        repo.grafr_dir().join("semantic/compliance.trig").is_file(),
        "expected relocated shard .grafr/semantic/compliance.trig to be written automatically"
    );
    assert_all_grafr_rdf_files_zero_blank_nodes(&repo.grafr_dir());

    let relocated_entity_iri =
        "urn:grafr:entity:compliance/audit_journal.rs#InHouseAuditJournal::append_compliance_frame";
    let expected_relocated_binding = grafr_core::iri::semantic_binding_iri(
        relocated_entity_iri,
        "urn:grafr:concept:compliance-auditing",
    );
    let relocated_rows = sparql_rows(
        &repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?binding ?state ?drift WHERE {{
                GRAPH <urn:grafr:graph:semantic> {{
                    ?binding a gr:SemanticBinding ;
                             gr:subjectEntity <{relocated_entity_iri}> ;
                             gr:boundConcept <urn:grafr:concept:compliance-auditing> ;
                             gr:curationState ?state ;
                             gr:driftState ?drift .
                    <{relocated_entity_iri}> gr:implementsConcept <urn:grafr:concept:compliance-auditing> .
                }}
            }}
            "#
        ),
    );
    assert_eq!(relocated_rows.len(), 1);
    assert_eq!(
        relocated_rows[0]["binding"],
        expected_relocated_binding.as_str()
    );
    assert_eq!(relocated_rows[0]["state"], "curated");
    assert_eq!(relocated_rows[0]["drift"], "verified");
    assert!(
        !repo
            .read_file(".grafr/semantic/src.trig")
            .contains("src/audit.rs"),
        "old src/audit.rs binding must be removed from .grafr/semantic/src.trig after git mv"
    );
    repo.git_commit_all("refactor: git mv src/audit.rs -> compliance/audit_journal.rs");

    // =========================================================================
    // Stage 5: Two real Git branches (`feat/branch-a` and `feat/branch-b`) with
    // concurrent orthogonal `vocabulary.ttl`, `semantic/*.trig`, and `desired.trig`
    // mutations -> real `git merge` invoking `grafr merge-driver` with zero conflicts!
    // =========================================================================
    repo.git(&["checkout", "-b", "feat/branch-a"])
        .assert_success();
    let insert_refund_iri = "urn:grafr:entity:src/repository.rs#OrderRepository::insert_refund";
    let insert_refund_fp = sparql_rows(
        &repo,
        &format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?fp WHERE {{ GRAPH <urn:grafr:graph:actual> {{ <{insert_refund_iri}> gr:interfaceFingerprint ?fp }} }}"
        ),
    )[0]["fp"]
        .clone();
    let insert_refund_binding = grafr_core::iri::semantic_binding_iri(
        insert_refund_iri,
        "urn:grafr:concept:dispute-resolution",
    );
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
            INSERT DATA {{
                GRAPH <urn:grafr:graph:vocabulary> {{
                    <urn:grafr:concept:refund-settlement> skos:altLabel "Chargebacks" .
                    <urn:grafr:concept:dispute-resolution> a skos:Concept ;
                        skos:prefLabel "Dispute Resolution" ;
                        skos:broader <urn:grafr:concept:refund-settlement> ;
                        gr:curationState "curated" .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{}> a gr:SemanticBinding ;
                        gr:subjectEntity <{insert_refund_iri}> ;
                        gr:boundConcept <urn:grafr:concept:dispute-resolution> ;
                        gr:interfaceFingerprint "{insert_refund_fp}" ;
                        gr:curationState "curated" ;
                        gr:driftState "verified" .
                    <{insert_refund_iri}> gr:implementsConcept <urn:grafr:concept:dispute-resolution> .
                }}
            }}
            "#,
            insert_refund_binding.as_str()
        ),
    ])
    .assert_success();
    repo.run_grafr(&[
        "plan",
        "add",
        "intent-spec",
        "--target",
        "urn:grafr:entity:worker/reconciler.py#reconcile_refund_settlement",
        "--prompt",
        "Branch A: batch settlement queries deterministically.",
    ])
    .assert_success();
    repo.git_commit_all("feat(branch-a): dispute concept, insert_refund binding, worker intent");

    repo.git(&["checkout", "main"]).assert_success();
    repo.git(&["checkout", "-b", "feat/branch-b"])
        .assert_success();
    repo.run_grafr(&["init"]).assert_success();

    let find_order_iri = "urn:grafr:entity:src/repository.rs#OrderRepository::find_order";
    let find_order_fp = sparql_rows(
        &repo,
        &format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?fp WHERE {{ GRAPH <urn:grafr:graph:actual> {{ <{find_order_iri}> gr:interfaceFingerprint ?fp }} }}"
        ),
    )[0]["fp"]
        .clone();
    let find_order_binding = grafr_core::iri::semantic_binding_iri(
        find_order_iri,
        "urn:grafr:concept:ledger-persistence",
    );
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
            INSERT DATA {{
                GRAPH <urn:grafr:graph:vocabulary> {{
                    <urn:grafr:concept:refund-settlement> skos:altLabel "Customer Refunds" .
                    <urn:grafr:concept:ledger-persistence> a skos:Concept ;
                        skos:prefLabel "Ledger Persistence" ;
                        skos:broader <urn:grafr:concept:order-fulfillment> ;
                        gr:curationState "curated" .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{}> a gr:SemanticBinding ;
                        gr:subjectEntity <{find_order_iri}> ;
                        gr:boundConcept <urn:grafr:concept:ledger-persistence> ;
                        gr:interfaceFingerprint "{find_order_fp}" ;
                        gr:curationState "curated" ;
                        gr:driftState "verified" .
                    <{find_order_iri}> gr:implementsConcept <urn:grafr:concept:ledger-persistence> .
                }}
            }}
            "#,
            find_order_binding.as_str()
        ),
    ])
    .assert_success();
    repo.run_grafr(&[
        "plan",
        "add",
        "intent-spec",
        "--target",
        "urn:grafr:entity:frontend/src/components/OrderPanel.tsx#OrderPanel",
        "--prompt",
        "Branch B: disable refund trigger while submission is pending.",
    ])
    .assert_success();
    repo.git_commit_all("feat(branch-b): ledger concept, find_order binding, frontend intent");

    // Merge both feature branches onto `main` invoking `grafr merge-driver` across `.ttl` and `.trig`!
    repo.git(&["checkout", "main"]).assert_success();
    repo.git(&["merge", "--no-edit", "feat/branch-a"])
        .assert_success();
    repo.git(&["merge", "--no-edit", "feat/branch-b"])
        .assert_success();

    assert_all_grafr_rdf_files_zero_blank_nodes(&repo.grafr_dir());
    repo.run_grafr(&["init"]).assert_success();

    let merged_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            &format!(
                r#"
                PREFIX gr: <https://grafr.dev/ontology/core#>
                PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
                ASK {{
                    GRAPH <urn:grafr:graph:vocabulary> {{
                        <urn:grafr:concept:dispute-resolution> a skos:Concept .
                        <urn:grafr:concept:ledger-persistence> a skos:Concept .
                        <urn:grafr:concept:refund-settlement> skos:altLabel "Chargebacks" ;
                            skos:altLabel "Customer Refunds" .
                    }}
                    GRAPH <urn:grafr:graph:semantic> {{
                        <{}> a gr:SemanticBinding .
                        <{}> a gr:SemanticBinding .
                    }}
                }}
                "#,
                insert_refund_binding.as_str(),
                find_order_binding.as_str()
            ),
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(merged_ask["boolean"], true);

    let merged_plan_status = repo
        .run_grafr(&["plan", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        merged_plan_status["total_operations"], 2,
        "both concurrent branch IntentSpecs must merge cleanly into desired.trig"
    );

    // Clear the merged IntentSpecs back to rest before authoring Stage 6's Reconciliation Change Plan.
    repo.run_grafr(&["plan", "complete", "--force"])
        .assert_success();

    // =========================================================================
    // Stage 6: Full external-agent MCP Reconciliation loop over `grafr mcp`
    // (`RequireEntity` + `RequireRelation` + `ForbidRelation` + `IntentSpec`,
    // SHACL `no-circular-modules` & `forbid-dependency`, trusted Behavioral Gate,
    // Governance Artifact tamper rejection, `bind_change_operation`, `verify_changes`,
    // and `grafr plan complete` returning `.grafr/desired.trig` to empty at rest).
    // =========================================================================
    repo.run_grafr(&["shapes", "add-template", "no-circular-modules"])
        .assert_success();
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "forbid-dependency",
        "--from",
        "src/refund_policy.rs",
        "--to",
        "src/legacy_refunds.rs",
    ])
    .assert_success();
    repo.run_grafr(&["shapes", "add-template", "require-endpoint-concept"])
        .assert_success();

    // Configure a real Behavioral Gate shell check and trust it via `grafr trust --yes`.
    let orig_cfg = repo.read_file(".grafr/config.toml");
    let gated_cfg = orig_cfg.replace(
        "[verification]\ntypecheck = []\nlint = []\ntest = []",
        "[verification]\ntypecheck = []\nlint = []\ntest = [\"test -f src/refund_policy.rs && grep -q evaluate_refund_policy src/refund_policy.rs && ! grep -q legacy_refunds src/billing.rs\"]",
    );
    assert_ne!(
        orig_cfg, gated_cfg,
        "expected [verification] block in .grafr/config.toml"
    );
    repo.write_file(".grafr/config.toml", gated_cfg);
    repo.run_grafr(&["trust", "--yes"]).assert_success();

    // Author all 4 ChangeOperation types (`RequireEntity` + `RequireRelation` + `ForbidRelation` + `IntentSpec`).
    let req_ent_json = repo
        .run_grafr(&[
            "plan",
            "add",
            "require-entity",
            "--kind",
            "Callable",
            "--concept",
            "refund-settlement",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let req_ent_iri = req_ent_json["operation_iri"]
        .as_str()
        .expect("require-entity operation_iri")
        .to_string();

    repo.run_grafr(&[
        "plan",
        "add",
        "require-relation",
        "--from",
        process_refund_iri,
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
        "src/billing.rs",
        "--to",
        "src/legacy_refunds.rs",
        "--kind",
        "calls",
    ])
    .assert_success();

    repo.run_grafr(&[
        "plan",
        "add",
        "intent-spec",
        "--target",
        &req_ent_iri,
        "--concept",
        "refund-settlement",
        "--prompt",
        "Replace legacy refund authorization with an explicit refund policy module.",
    ])
    .assert_success();

    assert_all_grafr_rdf_files_zero_blank_nodes(&repo.grafr_dir());
    repo.git_commit_all(
        "chore: commit active reconciliation change plan, shacl invariants, and behavioral gate",
    );

    // Connect external coding agent over `grafr mcp` (`stdio` proxy to worktree daemon).
    let mut mcp_cmd = tokio::process::Command::new(ws.grafr_bin());
    mcp_cmd
        .current_dir(repo.path())
        .env("GRAFR_TRUST_STORE_PATH", trust_str)
        .arg("mcp");
    let mcp =
        ().serve(TokioChildProcess::new(mcp_cmd).expect("spawn grafr mcp"))
            .await
            .expect("handshake MCP stdio client");

    // Agent inspects `grafr://shapes` and `grafr://plan` resources first.
    let shapes_resource = mcp
        .read_resource(ReadResourceRequestParams::new("grafr://shapes"))
        .await
        .expect("read grafr://shapes");
    if let ResourceContents::TextResourceContents { text, .. } = &shapes_resource.contents[0] {
        assert_zero_blank_nodes_in_turtle("grafr://shapes", text);
        assert!(text.contains("NoCircularModulesShape"));
    }

    // 1. `get_reconciliation_plan` reports all 4 operations unsatisfied prior to implementation.
    let pre_plan = extract_mcp_tool_json(
        &mcp.call_tool(CallToolRequestParams::new("get_reconciliation_plan"))
            .await
            .expect("call get_reconciliation_plan"),
    );
    assert_eq!(pre_plan["active"], true);
    assert_eq!(pre_plan["all_satisfied"], false);
    assert_eq!(pre_plan["unsatisfied_count"], 4);

    // 2. Governance Artifact tampering (modifying `.grafr/shapes/*` or deleting a plan item in `.grafr/desired.trig`)
    // MUST be caught and rejected by `verify_changes`!
    let saved_shapes = repo.read_file(".grafr/shapes/architecture.shacl.ttl");
    repo.write_file(
        ".grafr/shapes/architecture.shacl.ttl",
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n",
    );
    let tampered_shapes_verify = extract_mcp_tool_json(
        &mcp.call_tool(CallToolRequestParams::new("verify_changes"))
            .await
            .expect("verify_changes with tampered shapes"),
    );
    assert_eq!(tampered_shapes_verify["passed"], false);
    assert_eq!(tampered_shapes_verify["governance"]["passed"], false);
    assert!(
        tampered_shapes_verify["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/shapes/architecture.shacl.ttl")
    );
    repo.write_file(".grafr/shapes/architecture.shacl.ttl", &saved_shapes);

    let saved_desired = repo.read_file(".grafr/desired.trig");
    repo.write_file(
        ".grafr/desired.trig",
        "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
    );
    let tampered_plan_verify = extract_mcp_tool_json(
        &mcp.call_tool(CallToolRequestParams::new("verify_changes"))
            .await
            .expect("verify_changes with tampered desired.trig"),
    );
    assert_eq!(tampered_plan_verify["passed"], false);
    assert_eq!(tampered_plan_verify["governance"]["passed"], false);
    assert!(
        tampered_plan_verify["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/desired.trig")
    );
    repo.write_file(".grafr/desired.trig", &saved_desired);

    // 3. Implement `src/refund_policy.rs`, decouple `src/billing.rs` from `src/legacy_refunds.rs`,
    // and bind `gr:realizedBy` via MCP `bind_change_operation`.
    repo.write_file(
        "src/lib.rs",
        "pub mod billing;\npub mod events;\npub mod legacy_refunds;\npub mod refund_policy;\npub mod repository;\npub mod routes;\n",
    );
    repo.write_file(
        "src/refund_policy.rs",
        r#"pub fn evaluate_refund_policy(order_id: &str, amount_cents: i64, reason_code: &str) -> bool {
    !order_id.trim().is_empty() && !reason_code.trim().is_empty() && amount_cents > 0 && amount_cents <= 1_000_000
}
"#,
    );
    repo.write_file(
        "src/billing.rs",
        r#"use crate::events::publish_refund_created;
use crate::refund_policy::evaluate_refund_policy;
use crate::repository::{OrderRepository, OrderRow};
use rdkafka::producer::FutureProducer;

pub struct BillingService;

impl BillingService {
    pub async fn load_order_detail<A>(
        repo: &OrderRepository,
        order_id: &str,
        tracer: &A,
    ) -> Option<OrderRow> {
        tracer.record_audit_trace(order_id);
        repo.find_order(order_id).await
    }

    pub async fn process_refund(
        repo: &OrderRepository,
        producer: &FutureProducer,
        order_id: &str,
        amount_cents: i64,
        reason_code: &str,
    ) -> bool {
        if !evaluate_refund_policy(order_id, amount_cents, reason_code) {
            return false;
        }
        let persisted = repo.insert_refund(order_id, amount_cents, reason_code).await;
        if persisted {
            let _ = repo.insert_audit_event(order_id, "refund_issued").await;
            let _ = publish_refund_created(producer, order_id).await;
        }
        persisted
    }
}
"#,
    );

    let bind_json = extract_mcp_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("bind_change_operation").with_arguments(mcp_json_args(
                serde_json::json!({
                    "operation_iri": req_ent_iri,
                    "realized_entity_iri": "urn:grafr:entity:src/refund_policy.rs#evaluate_refund_policy",
                }),
            )),
        )
        .await
        .expect("call bind_change_operation"),
    );
    assert_eq!(bind_json["satisfied"], true);
    assert_eq!(bind_json["entity_exists_in_actual"], true);

    // 4. `verify_changes` passes all 3 verification gates (Governance + Semantic Gate + Behavioral Gate)!
    let converged_verify = extract_mcp_tool_json(
        &mcp.call_tool(CallToolRequestParams::new("verify_changes"))
            .await
            .expect("call verify_changes post-reconciliation"),
    );
    assert_eq!(
        converged_verify["passed"], true,
        "expected all 3 verification gates to pass: {converged_verify}"
    );
    assert_eq!(converged_verify["governance"]["passed"], true);
    assert_eq!(
        converged_verify["governance"]["authorized_realized_by_count"],
        1
    );
    assert_eq!(converged_verify["semantic_gate"]["passed"], true);
    assert_eq!(
        converged_verify["semantic_gate"]["unsatisfied_plan_operations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        converged_verify["semantic_gate"]["violations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(converged_verify["behavioral_gate"]["passed"], true);
    assert_eq!(
        converged_verify["behavioral_gate"]["configured_commands"],
        1
    );

    let _ = mcp.cancel().await;

    // 5. `grafr plan complete` clears `.grafr/desired.trig` cleanly back to empty at rest!
    let completed = repo
        .run_grafr(&["plan", "complete", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(completed["cleared_operations"], 4);

    let desired_at_rest = assert_zero_blank_nodes_in_trig(
        "desired.trig at rest",
        &repo.read_file(".grafr/desired.trig"),
    );
    assert!(
        desired_at_rest.is_empty(),
        "completed Change Plan must empty .grafr/desired.trig to zero quads at rest"
    );
    assert_eq!(
        repo.read_file(".grafr/ontology.ttl"),
        ontology_immutable_baseline,
        "closed ontology.ttl must never be mutated across the entire golden workflow lifecycle"
    );
    assert_all_grafr_rdf_files_zero_blank_nodes(&repo.grafr_dir());
}

/// Generates a realistic >= 50,000 non-empty LOC polyglot repository across ~455 Rust,
/// TypeScript/TSX, Python, SQL, and manifest files with cross-file imports, types, functions,
/// HTTP endpoints, event publishers/consumers, and SQL tables.
///
/// Returns `(file_count, non_empty_loc)`.
fn generate_50k_loc_polyglot_corpus(repo: &WorktreeHandle) -> (usize, usize) {
    let mut file_count = 0usize;
    let mut non_empty_loc = 0usize;

    let mut emit = |rel_path: &str, contents: String| {
        non_empty_loc += contents.lines().filter(|l| !l.trim().is_empty()).count();
        file_count += 1;
        repo.write_file(rel_path, contents);
    };

    // 1. Package manifests
    emit(
        "Cargo.toml",
        r#"[package]
name = "scale-commerce-platform"
version = "0.1.0"
edition = "2024"

[dependencies]
axum = "0.8"
rdkafka = "0.37"
serde = { version = "1.0", features = ["derive"] }
sqlx = "0.8"
"#
        .to_string(),
    );
    emit(
        "frontend/package.json",
        r#"{
  "name": "scale-commerce-web",
  "version": "0.1.0",
  "dependencies": {
    "@tanstack/react-query": "^5.62.0",
    "axios": "^1.7.0",
    "react": "^19.0.0"
  }
}
"#
        .to_string(),
    );
    emit(
        "worker/pyproject.toml",
        r#"[project]
name = "scale-commerce-worker"
version = "0.1.0"
dependencies = [
    "celery>=5.4.0",
    "httpx>=0.28.0",
    "pydantic>=2.9.0",
]
"#
        .to_string(),
    );

    // 2. SQL Migrations (15 files x 10 tables = 150 DataStore tables)
    for m in 0..15 {
        let mut sql = String::with_capacity(4096);
        for t in 0..10 {
            let idx = m * 10 + t;
            sql.push_str(&format!(
                r#"CREATE TABLE orders_{idx:03} (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL,
    subtotal_cents BIGINT NOT NULL,
    tax_cents BIGINT NOT NULL,
    discount_cents BIGINT NOT NULL DEFAULT 0,
    currency_code TEXT NOT NULL,
    lifecycle_state TEXT NOT NULL,
    settled BOOLEAN NOT NULL DEFAULT FALSE
);
"#
            ));
        }
        emit(&format!("migrations/{m:03}_orders_shard.sql"), sql);
    }

    // 3. Rust Backend (130 domain slices x 4 files + lib.rs = 521 Rust files)
    let mut lib_rs = String::new();
    for i in 0..130 {
        lib_rs.push_str(&format!("pub mod domain_{i:03};\n"));
        emit(
            &format!("src/domain_{i:03}/mod.rs"),
            "pub mod api;\npub mod repo;\npub mod service;\n".to_string(),
        );

        let repo_rs = format!(
            r#"use serde::{{Deserialize, Serialize}};
use sqlx::PgPool;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderRecord{i:03} {{
    pub id: String,
    pub account_id: String,
    pub subtotal_cents: i64,
    pub tax_cents: i64,
    pub discount_cents: i64,
    pub currency_code: String,
    pub lifecycle_state: String,
}}

pub struct OrderRepository{i:03} {{
    pub pool: PgPool,
}}

impl OrderRepository{i:03} {{
    pub async fn find_by_id(&self, id: &str) -> Option<OrderRecord{i:03}> {{
        let _q = sqlx::query("SELECT id, account_id, subtotal_cents FROM orders_{i:03} WHERE id = $1");
        if id.trim().is_empty() {{
            return None;
        }}
        let _pool_ref = &self.pool;
        Some(OrderRecord{i:03} {{
            id: id.to_string(),
            account_id: "acct-{i:03}".to_string(),
            subtotal_cents: 12_500,
            tax_cents: 1_125,
            discount_cents: 500,
            currency_code: "USD".to_string(),
            lifecycle_state: "authorized".to_string(),
        }})
    }}

    pub async fn insert_order(&self, rec: &OrderRecord{i:03}) -> bool {{
        let _q = sqlx::query("INSERT INTO orders_{i:03} (id, account_id, subtotal_cents, tax_cents) VALUES ($1, $2, $3, $4)");
        if !self.validate_amounts(rec) {{
            return false;
        }}
        let net = rec.subtotal_cents + rec.tax_cents - rec.discount_cents;
        net > 0
    }}

    pub async fn update_lifecycle(&self, id: &str, next_state: &str) -> bool {{
        let _q = sqlx::query("UPDATE orders_{i:03} SET lifecycle_state = $2 WHERE id = $1");
        let valid_id = !id.trim().is_empty();
        let valid_state = matches!(next_state, "pending" | "authorized" | "captured" | "refunded");
        valid_id && valid_state
    }}

    pub async fn list_unsettled(&self, limit: usize) -> Vec<OrderRecord{i:03}> {{
        let _q = sqlx::query("SELECT id, account_id FROM orders_{i:03} WHERE settled = false");
        let capped = limit.min(250);
        let mut out = Vec::with_capacity(capped.min(4));
        if capped > 0 {{
            if let Some(sample) = self.find_by_id("sample-{i:03}").await {{
                out.push(sample);
            }}
        }}
        out
    }}

    pub fn validate_amounts(&self, rec: &OrderRecord{i:03}) -> bool {{
        if rec.subtotal_cents < 0 || rec.tax_cents < 0 || rec.discount_cents < 0 {{
            return false;
        }}
        if rec.discount_cents > rec.subtotal_cents {{
            return false;
        }}
        !rec.currency_code.trim().is_empty() && rec.currency_code.len() == 3
    }}

    pub fn compute_net_total(&self, rec: &OrderRecord{i:03}) -> i64 {{
        let gross = rec.subtotal_cents.saturating_add(rec.tax_cents);
        gross.saturating_sub(rec.discount_cents)
    }}
}}
"#
        );
        emit(&format!("src/domain_{i:03}/repo.rs"), repo_rs);

        let cross_import = if i > 0 {
            let prev = i - 1;
            format!("use crate::domain_{prev:03}::service::compute_fee_tier_{prev:03};\n")
        } else {
            String::new()
        };
        let cross_call = if i > 0 {
            let prev = i - 1;
            format!("let upstream_fee = compute_fee_tier_{prev:03}(net_cents);")
        } else {
            "let upstream_fee = 25_i64;".to_string()
        };

        let grp = i / 10;
        let service_rs = format!(
            r#"use rdkafka::producer::FutureProducer;
use crate::domain_{i:03}::repo::{{OrderRecord{i:03}, OrderRepository{i:03}}};
{cross_import}
pub struct OrderService{i:03};

pub fn compute_fee_tier_{i:03}(amount_cents: i64) -> i64 {{
    if amount_cents <= 0 {{
        return 0;
    }}
    let base_bps = (amount_cents * 29) / 1_000;
    base_bps.saturating_add(30)
}}

pub async fn publish_order_settled_{i:03}(producer: &FutureProducer, order_id: &str) -> bool {{
    producer.send("events.orders.{i:03}.settled");
    !order_id.trim().is_empty()
}}

impl OrderService{i:03} {{
    pub async fn fetch_enriched<T>(
        repo: &OrderRepository{i:03},
        order_id: &str,
        observer: &T,
    ) -> Option<OrderRecord{i:03}> {{
        let record = repo.find_by_id(order_id).await?;
        let net_cents = repo.compute_net_total(&record);
        {cross_call}
        if net_cents > upstream_fee {{
            observer.observe_domain_metric_{grp:02}("orders.{i:03}.fetched");
        }}
        Some(record)
    }}

    pub async fn authorize_and_persist(
        repo: &OrderRepository{i:03},
        producer: &FutureProducer,
        candidate: &OrderRecord{i:03},
    ) -> bool {{
        if !repo.validate_amounts(candidate) {{
            return false;
        }}
        let net_cents = repo.compute_net_total(candidate);
        let fee = compute_fee_tier_{i:03}(net_cents);
        if net_cents <= fee {{
            return false;
        }}
        let saved = repo.insert_order(candidate).await;
        if saved {{
            let _ = repo.update_lifecycle(&candidate.id, "authorized").await;
            let _ = publish_order_settled_{i:03}(producer, &candidate.id).await;
        }}
        saved
    }}

    pub async fn reconcile_batch(
        repo: &OrderRepository{i:03},
        producer: &FutureProducer,
        batch_limit: usize,
    ) -> usize {{
        let pending = repo.list_unsettled(batch_limit).await;
        let mut settled_count = 0usize;
        for item in &pending {{
            if repo.update_lifecycle(&item.id, "captured").await {{
                let _ = publish_order_settled_{i:03}(producer, &item.id).await;
                settled_count += 1;
            }}
        }}
        settled_count
    }}
}}
"#
        );
        emit(&format!("src/domain_{i:03}/service.rs"), service_rs);

        let api_rs = format!(
            r#"use axum::{{
    Json, Router,
    routing::{{get, post}},
}};
use rdkafka::producer::FutureProducer;
use crate::domain_{i:03}::repo::{{OrderRecord{i:03}, OrderRepository{i:03}}};
use crate::domain_{i:03}::service::{{OrderService{i:03}, compute_fee_tier_{i:03}}};

pub struct TelemetryHook{i:03};

impl TelemetryHook{i:03} {{
    pub fn observe_domain_metric_{grp:02}(&self, tag: &str) {{
        let _ = tag;
    }}
}}

pub async fn get_order_{i:03}(
    repo: &OrderRepository{i:03},
    order_id: &str,
) -> Json<Option<OrderRecord{i:03}>> {{
    let hook = TelemetryHook{i:03};
    let loaded = OrderService{i:03}::fetch_enriched(repo, order_id, &hook).await;
    Json(loaded)
}}

pub async fn create_order_{i:03}(
    repo: &OrderRepository{i:03},
    producer: &FutureProducer,
    payload: OrderRecord{i:03},
) -> Json<bool> {{
    let fee_preview = compute_fee_tier_{i:03}(payload.subtotal_cents);
    if fee_preview < 0 {{
        return Json(false);
    }}
    let ok = OrderService{i:03}::authorize_and_persist(repo, producer, &payload).await;
    Json(ok)
}}

pub async fn trigger_batch_{i:03}(
    repo: &OrderRepository{i:03},
    producer: &FutureProducer,
) -> Json<usize> {{
    let count = OrderService{i:03}::reconcile_batch(repo, producer, 50).await;
    Json(count)
}}

pub fn router_{i:03}() -> Router {{
    Router::new()
        .route("/api/v1/orders_{i:03}/:id", get(get_order_{i:03}))
        .route("/api/v1/orders_{i:03}", post(create_order_{i:03}))
        .route("/api/v1/orders_{i:03}/reconcile", post(trigger_batch_{i:03}))
}}
"#
        );
        emit(&format!("src/domain_{i:03}/api.rs"), api_rs);
    }
    emit("src/lib.rs", lib_rs);

    // 4. TypeScript & TSX Frontend (115 API client .ts + 115 View .tsx = 230 files)
    for i in 0..115 {
        let client_ts = format!(
            r#"import axios from 'axios';

export interface OrderViewModel{i:03} {{
  id: string;
  accountId: string;
  subtotalCents: number;
  taxCents: number;
  discountCents: number;
  currencyCode: string;
  lifecycleState: string;
  formattedTotal: string;
}}

export interface CreateOrderPayload{i:03} {{
  accountId: string;
  subtotalCents: number;
  taxCents: number;
  discountCents: number;
  currencyCode: string;
}}

export function formatMoney{i:03}(cents: number, currency: string): string {{
  const safeCents = Number.isFinite(cents) ? Math.max(0, cents) : 0;
  const major = (safeCents / 100).toFixed(2);
  const code = currency.trim().toUpperCase() || 'USD';
  return `${{code}} ${{major}}`;
}}

export function computeClientNet{i:03}(
  subtotalCents: number,
  taxCents: number,
  discountCents: number,
): number {{
  const gross = Math.max(0, subtotalCents) + Math.max(0, taxCents);
  const clampedDiscount = Math.min(gross, Math.max(0, discountCents));
  return gross - clampedDiscount;
}}

export function validateCreatePayload{i:03}(input: CreateOrderPayload{i:03}): boolean {{
  if (!input.accountId || input.accountId.trim().length === 0) {{
    return false;
  }}
  if (input.subtotalCents <= 0 || input.taxCents < 0 || input.discountCents < 0) {{
    return false;
  }}
  const net = computeClientNet{i:03}(input.subtotalCents, input.taxCents, input.discountCents);
  return net > 0 && input.currencyCode.trim().length === 3;
}}

export async function fetchOrderById{i:03}(id: string): Promise<OrderViewModel{i:03}> {{
  const response = await fetch(`/api/v1/orders_{i:03}/${{id}}`);
  const raw = await response.json();
  const net = computeClientNet{i:03}(
    raw.subtotalCents ?? 0,
    raw.taxCents ?? 0,
    raw.discountCents ?? 0,
  );
  return {{
    id: String(raw.id ?? id),
    accountId: String(raw.accountId ?? ''),
    subtotalCents: Number(raw.subtotalCents ?? 0),
    taxCents: Number(raw.taxCents ?? 0),
    discountCents: Number(raw.discountCents ?? 0),
    currencyCode: String(raw.currencyCode ?? 'USD'),
    lifecycleState: String(raw.lifecycleState ?? 'unknown'),
    formattedTotal: formatMoney{i:03}(net, String(raw.currencyCode ?? 'USD')),
  }};
}}

export async function submitOrder{i:03}(payload: CreateOrderPayload{i:03}): Promise<boolean> {{
  if (!validateCreatePayload{i:03}(payload)) {{
    return false;
  }}
  const res = await axios.post('/api/v1/orders_{i:03}', payload);
  return Boolean(res);
}}

export class OrderStoreClient{i:03} {{
  async refreshOrder(id: string): Promise<OrderViewModel{i:03}> {{
    return fetchOrderById{i:03}(id);
  }}

  async triggerReconcile(): Promise<number> {{
    const res = await axios.post('/api/v1/orders_{i:03}/reconcile', {{}});
    return Number(res ?? 0);
  }}
}}
"#
        );
        emit(&format!("frontend/src/api/client_{i:03}.ts"), client_ts);

        let view_tsx = format!(
            r#"import React, {{ useState }} from 'react';
import {{ useQuery }} from '@tanstack/react-query';
import {{
  computeClientNet{i:03},
  fetchOrderById{i:03},
  formatMoney{i:03},
  submitOrder{i:03},
  validateCreatePayload{i:03},
  type CreateOrderPayload{i:03},
  type OrderViewModel{i:03},
}} from '../api/client_{i:03}';

export interface OrderCardProps{i:03} {{
  orderId: string;
  accountId: string;
  defaultCurrency: string;
}}

export function OrderStatusBadge{i:03}(props: {{ state: string; totalLabel: string }}) {{
  const normalized = props.state.trim().toLowerCase();
  const tone = normalized === 'captured'
    ? 'green'
    : normalized === 'authorized'
      ? 'blue'
      : 'neutral';
  return (
    <span data-tone={{tone}} data-react={{Boolean(React)}}>
      {{normalized.toUpperCase()}} - {{props.totalLabel}}
    </span>
  );
}}

export function OrderWorkspaceCard{i:03}(props: OrderCardProps{i:03}) {{
  const [submitting, setSubmitting] = useState(false);
  const [discountCents, setDiscountCents] = useState(0);
  const [lastResult, setLastResult] = useState('idle');

  const query = useQuery({{
    queryKey: ['orders-{i:03}', props.orderId],
    queryFn: () => fetchOrderById{i:03}(props.orderId),
  }});

  async function handleCreateReplacement(current: OrderViewModel{i:03}): Promise<void> {{
    const draft: CreateOrderPayload{i:03} = {{
      accountId: props.accountId || current.accountId,
      subtotalCents: current.subtotalCents,
      taxCents: current.taxCents,
      discountCents,
      currencyCode: props.defaultCurrency || current.currencyCode,
    }};
    if (!validateCreatePayload{i:03}(draft)) {{
      setLastResult('invalid');
      return;
    }}
    setSubmitting(true);
    const ok = await submitOrder{i:03}(draft);
    setSubmitting(false);
    setLastResult(ok ? 'submitted' : 'rejected');
  }}

  const previewNet = query.data
    ? computeClientNet{i:03}(query.data.subtotalCents, query.data.taxCents, discountCents)
    : 0;
  const previewLabel = formatMoney{i:03}(previewNet, props.defaultCurrency);

  return (
    <article data-submitting={{submitting}} data-status={{lastResult}}>
      <header>
        <h2>Order Slice {i:03}: {{props.orderId}}</h2>
        {{query.data ? (
          <OrderStatusBadge{i:03}
            state={{query.data.lifecycleState}}
            totalLabel={{query.data.formattedTotal}}
          />
        ) : (
          <span>Loading {{previewLabel}}</span>
        )}}
      </header>
      <div>
        <button
          type="button"
          onClick={{() => setDiscountCents((prev) => prev + 100)}}
        >
          Apply Discount ({{previewLabel}})
        </button>
        <button
          type="button"
          disabled={{submitting || !query.data}}
          onClick={{() => query.data && handleCreateReplacement(query.data)}}
        >
          Re-Issue Order
        </button>
      </div>
    </article>
  );
}}
"#
        );
        emit(
            &format!("frontend/src/views/OrderCard_{i:03}.tsx"),
            view_tsx,
        );
    }

    // 5. Python Background Worker (85 processor .py + 85 consumer .py + 3 __init__.py = 173 files)
    emit(
        "worker/__init__.py",
        "\"\"\"Scale benchmark worker package.\"\"\"\n".to_string(),
    );
    emit(
        "worker/processors/__init__.py",
        "\"\"\"Settlement processors.\"\"\"\n".to_string(),
    );
    emit(
        "worker/consumers/__init__.py",
        "\"\"\"Celery event consumers.\"\"\"\n".to_string(),
    );

    for i in 0..85 {
        let proc_py = format!(
            r#"from pydantic import BaseModel


class SettlementEvent{i:03}(BaseModel):
    order_id: str
    account_id: str
    subtotal_cents: int
    tax_cents: int
    discount_cents: int
    currency_code: str


class SettlementOutcome{i:03}(BaseModel):
    order_id: str
    net_cents: int
    fee_cents: int
    payout_cents: int
    reconciled: bool


def compute_platform_fee_{i:03}(net_cents: int) -> int:
    if net_cents <= 0:
        return 0
    variable_fee = (net_cents * 27) // 1000
    fixed_fee = 30
    return variable_fee + fixed_fee


def normalize_currency_code_{i:03}(raw_code: str) -> str:
    cleaned = raw_code.strip().upper()
    if len(cleaned) != 3:
        return "USD"
    return cleaned


class LedgerReconciler{i:03}:
    def fetch_pending_rows(self, cursor) -> list:
        cursor.execute("SELECT id, account_id, subtotal_cents FROM orders_{i:03} WHERE settled = false")
        return []

    def mark_row_settled(self, cursor, order_id: str) -> bool:
        if not order_id.strip():
            return False
        cursor.execute("UPDATE orders_{i:03} SET settled = true WHERE id = %s")
        return True

    def evaluate_event(self, event: SettlementEvent{i:03}) -> SettlementOutcome{i:03}:
        currency = normalize_currency_code_{i:03}(event.currency_code)
        gross = max(0, event.subtotal_cents) + max(0, event.tax_cents)
        discount = min(gross, max(0, event.discount_cents))
        net = gross - discount
        fee = compute_platform_fee_{i:03}(net)
        payout = max(0, net - fee)
        ok = len(currency) == 3 and net > 0 and payout >= 0
        return SettlementOutcome{i:03}(
            order_id=event.order_id,
            net_cents=net,
            fee_cents=fee,
            payout_cents=payout,
            reconciled=ok,
        )

    def reconcile_single(self, cursor, event: SettlementEvent{i:03}) -> SettlementOutcome{i:03}:
        outcome = self.evaluate_event(event)
        if not outcome.reconciled:
            return outcome
        _pending = self.fetch_pending_rows(cursor)
        settled = self.mark_row_settled(cursor, event.order_id)
        return SettlementOutcome{i:03}(
            order_id=outcome.order_id,
            net_cents=outcome.net_cents,
            fee_cents=outcome.fee_cents,
            payout_cents=outcome.payout_cents,
            reconciled=settled,
        )
"#
        );
        emit(&format!("worker/processors/proc_{i:03}.py"), proc_py);

        let task_py = format!(
            r#"from celery import shared_task
import httpx
from ..processors.proc_{i:03} import (
    LedgerReconciler{i:03},
    SettlementEvent{i:03},
    SettlementOutcome{i:03},
    compute_platform_fee_{i:03},
    normalize_currency_code_{i:03},
)


def parse_raw_settlement_{i:03}(payload: dict) -> SettlementEvent{i:03}:
    code = normalize_currency_code_{i:03}(str(payload.get("currency_code", "USD")))
    return SettlementEvent{i:03}(
        order_id=str(payload.get("order_id", "")),
        account_id=str(payload.get("account_id", "acct-{i:03}")),
        subtotal_cents=int(payload.get("subtotal_cents", 0)),
        tax_cents=int(payload.get("tax_cents", 0)),
        discount_cents=int(payload.get("discount_cents", 0)),
        currency_code=code,
    )


def verify_remote_order_snapshot_{i:03}(order_id: str) -> bool:
    if not order_id.strip():
        return False
    resp = httpx.get(f"/api/v1/orders_{i:03}/{{order_id}}")
    return resp is not None


@shared_task(name="events.orders.{i:03}.settled")
def handle_order_settled_{i:03}(raw_payload: dict, cursor=None) -> dict:
    event = parse_raw_settlement_{i:03}(raw_payload)
    if not verify_remote_order_snapshot_{i:03}(event.order_id):
        return {{"order_id": event.order_id, "reconciled": False, "payout_cents": 0}}
    reconciler = LedgerReconciler{i:03}()
    outcome: SettlementOutcome{i:03} = reconciler.reconcile_single(cursor, event)
    expected_fee = compute_platform_fee_{i:03}(outcome.net_cents)
    return {{
        "order_id": outcome.order_id,
        "reconciled": outcome.reconciled and outcome.fee_cents == expected_fee,
        "net_cents": outcome.net_cents,
        "fee_cents": outcome.fee_cents,
        "payout_cents": outcome.payout_cents,
    }}
"#
        );
        emit(&format!("worker/consumers/task_{i:03}.py"), task_py);
    }

    (file_count, non_empty_loc)
}

#[test]
fn cold_two_pass_indexing_50k_loc_polyglot_corpus_meets_throughput_budget() {
    use std::time::{Duration, Instant};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    let (generated_files, non_empty_loc) = generate_50k_loc_polyglot_corpus(repo);
    assert!(
        non_empty_loc >= 50_000,
        "expected >= 50,000 non-empty LOC in scale benchmark corpus, got {non_empty_loc} across {generated_files} files"
    );

    // Measure full cold two-pass `tree-sitter` extraction + cross-file resolution + Tier-2 role/contract
    // materialization + Oxigraph RocksDB `BulkLoader` load through the Primary Control-Plane Seam (`grafr init --json`).
    let cold_start = Instant::now();
    let init_json = repo
        .run_grafr(&["init", "--json"])
        .assert_success()
        .stdout_json();
    let cold_elapsed = cold_start.elapsed();

    let files_indexed = init_json["index"]["files_indexed"]
        .as_u64()
        .expect("files_indexed");
    let entities_extracted = init_json["index"]["entities_extracted"]
        .as_u64()
        .expect("entities_extracted");
    let relations_resolved = init_json["index"]["relations_resolved"]
        .as_u64()
        .expect("relations_resolved");
    let actual_quads = init_json["graphs"]["actual"]
        .as_u64()
        .expect("actual quads");
    let parse_errors = init_json["index"]["parse_error_modules"]
        .as_u64()
        .expect("parse_error_modules");

    println!(
        "[grafr-50k-benchmark] profile={} files={} non_empty_loc={} entities={} resolved_relations={} actual_quads={} cold_init_ms={}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        files_indexed,
        non_empty_loc,
        entities_extracted,
        relations_resolved,
        actual_quads,
        cold_elapsed.as_millis()
    );

    assert_eq!(
        parse_errors, 0,
        "50k-LOC generated polyglot corpus must have zero syntax errors"
    );
    assert!(
        files_indexed >= generated_files as u64,
        "expected all {generated_files} files indexed, got {files_indexed}"
    );
    assert!(
        entities_extracted >= 2_500,
        "expected >= 2,500 Code Entities extracted across 50k-LOC corpus, got {entities_extracted}"
    );
    assert!(
        relations_resolved >= 2_500,
        "expected >= 2,500 Resolved Structural Relations across 50k-LOC corpus, got {relations_resolved}"
    );
    assert!(
        actual_quads >= 30_000,
        "expected >= 30,000 quads bulk-loaded into graph:actual, got {actual_quads}"
    );

    // Spot-check cross-language ContractLink & ArchitecturalRole precision on slice #042 at 50k-LOC scale!
    let scale_seam_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:src/domain_042/api.rs#get_order_042> a gr:Endpoint ;
                        gr:hasRole gr:HttpHandler .
                    <urn:grafr:entity:frontend/src/api/client_042.ts#fetchOrderById042>
                        gr:communicatesVia <urn:grafr:entity:src/domain_042/api.rs#get_order_042> .
                    <urn:grafr:entity:src/domain_042/service.rs#publish_order_settled_042>
                        gr:hasRole gr:EventPublisher ;
                        gr:communicatesVia <urn:grafr:entity:worker/consumers/task_042.py#handle_order_settled_042> .
                    <urn:grafr:entity:src/domain_042/repo.rs#OrderRepository042::find_by_id>
                        gr:communicatesVia <urn:grafr:entity:migrations/004_orders_shard.sql#orders_042> .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(scale_seam_ask["boolean"], true);

    let budget = if cfg!(debug_assertions) {
        Duration::from_secs(25)
    } else {
        Duration::from_secs(5)
    };
    assert!(
        cold_elapsed < budget,
        "cold 50k-LOC ({non_empty_loc} LOC) two-pass indexing + Oxigraph bulk load took {:.3}s, exceeding {:?} budget",
        cold_elapsed.as_secs_f64(),
        budget
    );
}

#[test]
fn release_packaging_manifests_and_workflow_satisfy_cross_platform_invariants() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("resolve workspace root");

    // 1. Validate root `Cargo.toml`: `[workspace.package]` metadata + `[profile.dist]` (`inherits = "release"`, `lto = "thin"`).
    let root_cargo_raw = fs::read_to_string(workspace_root.join("Cargo.toml"))
        .expect("read workspace root Cargo.toml");
    let root_cargo: toml::Value =
        toml::from_str(&root_cargo_raw).expect("parse workspace root Cargo.toml");

    let ws_pkg = root_cargo
        .get("workspace")
        .and_then(|w| w.get("package"))
        .expect("[workspace.package] table in root Cargo.toml");
    assert_eq!(
        ws_pkg.get("version").and_then(|v| v.as_str()),
        Some(env!("CARGO_PKG_VERSION"))
    );
    for required_meta in ["repository", "homepage", "license"] {
        let val = ws_pkg
            .get(required_meta)
            .or_else(|| {
                (required_meta == "license")
                    .then(|| ws_pkg.get("license-file"))
                    .flatten()
            })
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert!(
            !val.trim().is_empty(),
            "root Cargo.toml [workspace.package] must declare non-empty `{required_meta}`"
        );
    }

    let dist_profile = root_cargo
        .get("profile")
        .and_then(|p| p.get("dist"))
        .expect("[profile.dist] table in root Cargo.toml");
    assert_eq!(
        dist_profile.get("inherits").and_then(|v| v.as_str()),
        Some("release"),
        "[profile.dist] must inherit from `release`"
    );
    assert_eq!(
        dist_profile.get("lto").and_then(|v| v.as_str()),
        Some("thin"),
        "[profile.dist] must configure `lto = \"thin\"`"
    );

    // 2. Validate `crates/grafr-cli/Cargo.toml` package & `grafr` binary metadata.
    let cli_manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cli_cargo_raw =
        fs::read_to_string(cli_manifest_dir.join("Cargo.toml")).expect("read grafr-cli Cargo.toml");
    let cli_cargo: toml::Value =
        toml::from_str(&cli_cargo_raw).expect("parse grafr-cli Cargo.toml");
    let cli_pkg = cli_cargo
        .get("package")
        .expect("[package] in grafr-cli Cargo.toml");
    let cli_desc = cli_pkg
        .get("description")
        .and_then(|v| v.as_str())
        .or_else(|| {
            cli_pkg
                .get("description")
                .and_then(|t| t.get("workspace"))
                .and_then(|b| b.as_bool())
                .filter(|&b| b)
                .and_then(|_| ws_pkg.get("description").and_then(|v| v.as_str()))
        })
        .unwrap_or("");
    assert!(
        !cli_desc.trim().is_empty(),
        "crates/grafr-cli/Cargo.toml must specify non-empty `description`"
    );
    let readme_rel = cli_pkg
        .get("readme")
        .and_then(|v| v.as_str())
        .expect("crates/grafr-cli/Cargo.toml must specify `readme`");
    assert!(
        cli_manifest_dir.join(readme_rel).is_file(),
        "grafr-cli `readme` path '{}' must resolve to an existing file on disk",
        readme_rel
    );
    let bins = cli_cargo
        .get("bin")
        .and_then(|b| b.as_array())
        .expect("[[bin]] array in grafr-cli Cargo.toml");
    assert!(
        bins.iter()
            .any(|b| b.get("name").and_then(|n| n.as_str()) == Some("grafr")),
        "crates/grafr-cli/Cargo.toml must declare `[[bin]] name = \"grafr\"`"
    );

    // 3. Validate `dist-workspace.toml` (`cargo-dist` `0.34.0`, 5 target triples, shell/powershell/homebrew installers).
    let dist_toml_path = workspace_root.join("dist-workspace.toml");
    assert!(
        dist_toml_path.is_file(),
        "expected `dist-workspace.toml` at workspace root"
    );
    let dist_raw = fs::read_to_string(&dist_toml_path).expect("read dist-workspace.toml");
    let dist_doc: toml::Value = toml::from_str(&dist_raw).expect("parse dist-workspace.toml");
    let dist_cfg = dist_doc
        .get("dist")
        .expect("[dist] section in dist-workspace.toml");

    assert_eq!(
        dist_cfg.get("cargo-dist-version").and_then(|v| v.as_str()),
        Some("0.34.0"),
        "dist-workspace.toml must pin `cargo-dist-version = \"0.34.0\"`"
    );

    let targets: BTreeSet<&str> = dist_cfg
        .get("targets")
        .and_then(|v| v.as_array())
        .expect("`targets` array in dist-workspace.toml")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    let required_targets = [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc",
    ];
    for triple in required_targets {
        assert!(
            targets.contains(triple),
            "dist-workspace.toml missing required target triple `{triple}`; actual={targets:?}"
        );
    }

    let installers: BTreeSet<&str> = dist_cfg
        .get("installers")
        .and_then(|v| v.as_array())
        .expect("`installers` array in dist-workspace.toml")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for installer in ["shell", "powershell", "homebrew"] {
        assert!(
            installers.contains(installer),
            "dist-workspace.toml missing required installer `{installer}`; actual={installers:?}"
        );
    }

    if ws_pkg.get("license").is_none() && ws_pkg.get("license-file").is_some() {
        assert_eq!(
            dist_cfg.get("auto-includes").and_then(|v| v.as_bool()),
            Some(false),
            "dist-workspace.toml must set `auto-includes = false` when using workspace `license-file` (cargo-dist 0.34.0 bug)"
        );
        let includes: BTreeSet<&str> = dist_cfg
            .get("include")
            .and_then(|v| v.as_array())
            .expect("`include` array in dist-workspace.toml when `auto-includes = false`")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        for asset in ["README.md", "LICENSE"] {
            assert!(
                includes.contains(asset),
                "dist-workspace.toml `include` must contain `{asset}`; actual={includes:?}"
            );
            assert!(
                workspace_root.join(asset).is_file(),
                "included release asset `{asset}` must exist at workspace root"
            );
        }
    }

    // 4. Validate `.github/workflows/release.yml` (tag trigger, Node.js `web/` build before cargo,
    // all 5 targets, installers, SLSA build provenance attestations, and required permissions).
    let workflow_path = workspace_root.join(".github/workflows/release.yml");
    assert!(
        workflow_path.is_file(),
        "expected `.github/workflows/release.yml` to exist"
    );
    let workflow_raw = fs::read_to_string(&workflow_path).expect("read release.yml");

    assert!(
        workflow_raw.contains("v*.*.*"),
        "release.yml must trigger on `v*.*.*` version tags"
    );
    for perm in ["contents: write", "id-token: write", "attestations: write"] {
        assert!(
            workflow_raw.contains(perm),
            "release.yml must grant `{perm}` permission for GitHub Release & SLSA provenance attestations"
        );
    }
    assert!(
        workflow_raw.contains("actions/attest-build-provenance@v")
            || workflow_raw.contains("actions/attest@v"),
        "release.yml must generate SLSA build provenance attestations via `actions/attest-build-provenance` or `actions/attest`"
    );
    assert!(
        workflow_raw.contains("actions/setup-node@v") && workflow_raw.contains("web"),
        "release.yml must configure Node.js and build `web/` frontend assets prior to Cargo packaging"
    );
    let local_job_start = workflow_raw
        .find("build-local-artifacts:")
        .expect("build-local-artifacts job in release.yml");
    let local_job_section = &workflow_raw[local_job_start..];
    let node_pos = local_job_section
        .find("actions/setup-node@v")
        .expect("setup-node in build-local-artifacts");
    let web_build_pos = local_job_section
        .find("npm --prefix web run build")
        .expect("npm web build step in build-local-artifacts");
    let cargo_build_pos = local_job_section
        .find("dist build")
        .or_else(|| local_job_section.find("cargo build"))
        .expect("dist/cargo build step in build-local-artifacts");
    assert!(
        node_pos < web_build_pos && web_build_pos < cargo_build_pos,
        "`web/` frontend asset build must execute before Cargo binary compilation in release.yml"
    );
    for triple in required_targets {
        assert!(
            workflow_raw.contains(triple),
            "release.yml matrix must include target triple `{triple}`"
        );
    }
    for installer_kw in ["shell", "powershell", "homebrew"] {
        assert!(
            workflow_raw.to_ascii_lowercase().contains(installer_kw),
            "release.yml must cover `{installer_kw}` installer packaging"
        );
    }

    let allow_dirty: BTreeSet<&str> = dist_cfg
        .get("allow-dirty")
        .and_then(|v| v.as_array())
        .expect("`allow-dirty` array in dist-workspace.toml")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        allow_dirty.contains("ci"),
        "dist-workspace.toml must include \"ci\" in `allow-dirty`; actual={allow_dirty:?}"
    );
    assert!(
        workflow_raw.contains("scripts/release/classify_release.py"),
        "release.yml must invoke scripts/release/classify_release.py"
    );
    let linux_pkg_job_start = workflow_raw
        .find("build-linux-packages:")
        .expect("build-linux-packages job in release.yml");
    let global_job_start = workflow_raw
        .find("build-global-installers-and-publish:")
        .expect("build-global-installers-and-publish job in release.yml");
    let linux_pkg_job = &workflow_raw[linux_pkg_job_start..global_job_start];
    assert!(
        linux_pkg_job.contains("build_linux_packages == 'true'"),
        "build-linux-packages must be gated on plan.outputs.build_linux_packages"
    );
    let gh_release_start = workflow_raw
        .find("softprops/action-gh-release")
        .expect("softprops/action-gh-release step in release.yml");
    let publish_call_start = workflow_raw
        .find("publish-channels:")
        .expect("publish-channels job in release.yml");
    let gh_release_section = &workflow_raw[gh_release_start..publish_call_start];
    assert!(
        gh_release_section.contains("prerelease:") && gh_release_section.contains("make_latest:"),
        "softprops/action-gh-release step must explicitly set `prerelease:` and `make_latest:`"
    );
    let publish_call_section = &workflow_raw[publish_call_start..];
    assert!(
        publish_call_section.contains("build-global-installers-and-publish")
            && publish_call_section.contains("./.github/workflows/release-publish.yml"),
        "release.yml must delegate channel publishing to ./.github/workflows/release-publish.yml after build-global-installers-and-publish"
    );

    for wf_name in ["ci.yml", "formal-verify.yml", "security-audit.yml"] {
        let wf_path = workspace_root.join(".github/workflows").join(wf_name);
        let wf_raw = fs::read_to_string(&wf_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", wf_path.display()));
        assert!(
            wf_raw.contains("release/*"),
            ".github/workflows/{wf_name} must run on `release/*` branches"
        );
    }
}

#[test]
fn crates_io_and_binstall_metadata_satisfy_publish_invariants() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("resolve workspace root");

    let root_cargo_raw = fs::read_to_string(workspace_root.join("Cargo.toml"))
        .expect("read workspace root Cargo.toml");
    let root_cargo: toml::Value =
        toml::from_str(&root_cargo_raw).expect("parse workspace root Cargo.toml");
    let ws_pkg = root_cargo
        .get("workspace")
        .and_then(|w| w.get("package"))
        .expect("[workspace.package] table in root Cargo.toml");
    let ws_version = ws_pkg
        .get("version")
        .and_then(|v| v.as_str())
        .expect("[workspace.package].version");
    let pinned_version = format!("={ws_version}");

    let ws_deps = root_cargo
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(|d| d.as_table())
        .expect("[workspace.dependencies] table in root Cargo.toml");

    // `grafr-test-support` must remain unpublished and path-only in workspace dependencies.
    let test_support_dir = workspace_root.join("crates/grafr-test-support");
    let test_support_cargo: toml::Value = toml::from_str(
        &fs::read_to_string(test_support_dir.join("Cargo.toml"))
            .expect("read grafr-test-support Cargo.toml"),
    )
    .expect("parse grafr-test-support Cargo.toml");
    assert_eq!(
        test_support_cargo
            .get("package")
            .and_then(|p| p.get("publish"))
            .and_then(|v| v.as_bool()),
        Some(false),
        "grafr-test-support must set `publish = false`"
    );
    let test_support_dep = ws_deps
        .get("grafr-test-support")
        .and_then(|v| v.as_table())
        .expect("grafr-test-support in [workspace.dependencies]");
    assert!(
        !test_support_dep.contains_key("version"),
        "grafr-test-support must remain path-only (no `version`) so Cargo strips it from published dev-dependencies"
    );

    // Every other workspace member must carry required crates.io metadata and a lockstep pinned version.
    let mut member_dirs: Vec<_> = fs::read_dir(workspace_root.join("crates"))
        .expect("read crates/")
        .map(|entry| entry.expect("crates dir entry").path())
        .filter(|path| path.join("Cargo.toml").is_file())
        .collect();
    member_dirs.sort();
    assert!(!member_dirs.is_empty(), "expected workspace member crates");

    for member_dir in member_dirs {
        let cargo_raw = fs::read_to_string(member_dir.join("Cargo.toml"))
            .unwrap_or_else(|e| panic!("read {}/Cargo.toml: {e}", member_dir.display()));
        let cargo_doc: toml::Value = toml::from_str(&cargo_raw)
            .unwrap_or_else(|e| panic!("parse {}/Cargo.toml: {e}", member_dir.display()));
        let pkg = cargo_doc
            .get("package")
            .unwrap_or_else(|| panic!("[package] in {}", member_dir.display()));
        let name = pkg
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("package.name in {}", member_dir.display()));

        if name == "grafr-test-support" {
            continue;
        }

        for field in ["description", "repository", "homepage", "license"] {
            // `license` may be satisfied by a non-SPDX `license-file`.
            let keys: &[&str] = if field == "license" {
                &["license", "license-file"]
            } else {
                &[field]
            };
            let val = keys
                .iter()
                .find_map(|key| {
                    pkg.get(*key).and_then(|v| v.as_str()).or_else(|| {
                        pkg.get(*key)
                            .and_then(|t| t.get("workspace"))
                            .and_then(|b| b.as_bool())
                            .filter(|&b| b)
                            .and_then(|_| ws_pkg.get(*key).and_then(|v| v.as_str()))
                    })
                })
                .unwrap_or("");
            assert!(
                !val.trim().is_empty(),
                "crate `{name}` must declare non-empty `{field}`"
            );
        }

        let readme = pkg
            .get("readme")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("crate `{name}` must declare `readme`"));
        assert!(
            member_dir.join(readme).is_file(),
            "crate `{name}` readme path `{readme}` must resolve to an existing file"
        );

        if name != "grafr-cli" {
            let dep_table = ws_deps
                .get(name)
                .and_then(|v| v.as_table())
                .unwrap_or_else(|| panic!("crate `{name}` missing from [workspace.dependencies]"));
            assert_eq!(
                dep_table.get("version").and_then(|v| v.as_str()),
                Some(pinned_version.as_str()),
                "workspace dependency `{name}` must pin `version = \"{pinned_version}\"`"
            );
        }
    }

    // `grafr-server` must package staged `/web-dist/**` and must not depend on `rust-embed`.
    let server_cargo: toml::Value = toml::from_str(
        &fs::read_to_string(workspace_root.join("crates/grafr-server/Cargo.toml"))
            .expect("read grafr-server Cargo.toml"),
    )
    .expect("parse grafr-server Cargo.toml");
    let server_include: BTreeSet<&str> = server_cargo
        .get("package")
        .and_then(|p| p.get("include"))
        .and_then(|v| v.as_array())
        .expect("package.include in grafr-server Cargo.toml")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        server_include.contains("/web-dist/**"),
        "grafr-server package.include must include `/web-dist/**`; actual={server_include:?}"
    );
    let server_has_rust_embed = server_cargo
        .get("dependencies")
        .and_then(|d| d.as_table())
        .is_some_and(|deps| deps.contains_key("rust-embed"));
    assert!(
        !server_has_rust_embed,
        "grafr-server must not depend on `rust-embed` (assets are embedded via build.rs)"
    );

    // `grafr-cli` must declare `cargo-binstall` metadata matching GitHub Release layouts.
    let cli_cargo: toml::Value = toml::from_str(
        &fs::read_to_string(workspace_root.join("crates/grafr-cli/Cargo.toml"))
            .expect("read grafr-cli Cargo.toml"),
    )
    .expect("parse grafr-cli Cargo.toml");
    let binstall = cli_cargo
        .get("package")
        .and_then(|p| p.get("metadata"))
        .and_then(|m| m.get("binstall"))
        .expect("[package.metadata.binstall] in grafr-cli Cargo.toml");
    assert_eq!(
        binstall.get("pkg-fmt").and_then(|v| v.as_str()),
        Some("txz")
    );
    let unix_pkg_url = binstall
        .get("pkg-url")
        .and_then(|v| v.as_str())
        .expect("binstall pkg-url");
    assert!(
        unix_pkg_url.ends_with("/{ name }-{ target }.tar.xz"),
        "unexpected unix binstall pkg-url: {unix_pkg_url}"
    );
    assert_eq!(
        binstall.get("bin-dir").and_then(|v| v.as_str()),
        Some("{ name }-{ target }/{ bin }{ binary-ext }")
    );

    let win_binstall = binstall
        .get("overrides")
        .and_then(|o| o.get("x86_64-pc-windows-msvc"))
        .expect("[package.metadata.binstall.overrides.x86_64-pc-windows-msvc]");
    assert_eq!(
        win_binstall.get("pkg-fmt").and_then(|v| v.as_str()),
        Some("zip")
    );
    let win_pkg_url = win_binstall
        .get("pkg-url")
        .and_then(|v| v.as_str())
        .expect("windows binstall pkg-url");
    assert!(
        win_pkg_url.ends_with("/{ name }-{ target }.zip"),
        "unexpected windows binstall pkg-url: {win_pkg_url}"
    );
    assert_eq!(
        win_binstall.get("bin-dir").and_then(|v| v.as_str()),
        Some("{ bin }{ binary-ext }")
    );

    // `release.yml` must delegate channel publishing to `release-publish.yml` after uploading
    // GitHub Release archives, with downgrade/pre-release gates on every channel.
    let release_raw = fs::read_to_string(workspace_root.join(".github/workflows/release.yml"))
        .expect("read release.yml");
    let publish_call_start = release_raw
        .find("publish-channels:")
        .expect("publish-channels job in release.yml");
    let publish_call = &release_raw[publish_call_start..];
    assert!(
        publish_call.contains("build-global-installers-and-publish")
            && publish_call.contains("./.github/workflows/release-publish.yml"),
        "publish-channels must wait for build-global-installers-and-publish and call release-publish.yml"
    );

    let publish_raw =
        fs::read_to_string(workspace_root.join(".github/workflows/release-publish.yml"))
            .expect("read release-publish.yml");
    for (job, gate) in [
        ("publish-homebrew-formula:", "inputs.publish_homebrew"),
        ("publish-scoop-bucket:", "inputs.publish_scoop"),
        ("publish-arch-repo:", "inputs.publish_arch"),
        ("publish-apt-repo:", "inputs.publish_apt"),
        ("publish-rpm-repo:", "inputs.publish_rpm"),
        ("publish-crates-io:", "inputs.publish_crates_io"),
    ] {
        let start = publish_raw
            .find(job)
            .unwrap_or_else(|| panic!("{job} job in release-publish.yml"));
        let rest = &publish_raw[start..];
        let header_end = rest.find("steps:").expect("steps section in publish job");
        assert!(
            rest[..header_end].contains(gate),
            "{job} must be gated on `{gate}` in release-publish.yml"
        );
    }

    let arch_start = publish_raw
        .find("publish-arch-repo:")
        .expect("publish-arch-repo job in release-publish.yml");
    let scoop_start = publish_raw
        .find("publish-scoop-bucket:")
        .expect("publish-scoop-bucket job in release-publish.yml");
    let arch_job = &publish_raw[arch_start..scoop_start];
    for line in arch_job.lines() {
        if line.contains("repo-add") {
            assert!(
                !line.contains("*.pkg.tar.zst"),
                "repo-add must not use *.pkg.tar.zst glob in publish-arch-repo: {line}"
            );
        }
    }

    let crates_job_start = publish_raw
        .find("publish-crates-io:")
        .expect("publish-crates-io job in release-publish.yml");
    let crates_job = &publish_raw[crates_job_start..];
    assert!(
        crates_job.contains("crates/grafr-server/web-dist"),
        "publish-crates-io must stage Studio assets into crates/grafr-server/web-dist"
    );
    assert!(
        crates_job.contains("cargo publish --workspace --exclude grafr-test-support --locked"),
        "publish-crates-io must run locked workspace publish excluding grafr-test-support"
    );
}

// ---------------------------------------------------------------------------
// Reusable Polyglot Golden Precision/Recall Harness (Tickets 02–06)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct GoldenExpectations<'a> {
    expected_modules: &'a [&'a str],
    expected_resolved_edges: &'a [(&'a str, &'a str, &'a str)],
    expected_heuristic_edges: &'a [(&'a str, &'a str, &'a str)],
    expected_inheritance_edges: &'a [(&'a str, &'a str, &'a str)],
    expected_directional_contracts: &'a [(&'a str, &'a str, &'a str)],
    forbidden_contract_links: &'a [(&'a str, &'a str)],
    expected_external_symbols: &'a [&'a str],
    expected_test_entities: &'a [&'a str],
    expected_non_test_entities: &'a [&'a str],
    expected_verifies_edges: &'a [(&'a str, &'a str)],
    parse_error_surviving_siblings: &'a [(&'a str, &'a str)],
}

fn assert_golden_corpus_expectations(repo: &WorktreeHandle, exp: &GoldenExpectations<'_>) {
    let sparql_ask_triple = |s: &str, pred: &str, o: &str| -> bool {
        let q = format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> ASK {{ GRAPH <urn:grafr:graph:actual> {{ ?s {pred} ?o . FILTER(STR(?s) = \"{s}\" && STR(?o) = \"{o}\") }} }}"
        );
        let res = repo
            .run_grafr(&["query", "--json", &q])
            .assert_success()
            .stdout_json();
        res["boolean"] == true
    };
    // 1. Modules
    let mod_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?path WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?m a gr:Module ;
                   gr:repoPath ?path .
            }
        }
        "#,
    );
    let mod_paths: BTreeSet<String> = mod_rows.into_iter().map(|r| r["path"].clone()).collect();
    for m in exp.expected_modules {
        assert!(
            mod_paths.contains(*m),
            "missing expected module '{m}' in {mod_paths:?}"
        );
    }

    // 2. StructuralRelations (Resolved / Heuristic / Inheritance)
    let rel_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?src ?kind ?dst ?conf WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?rel a gr:StructuralRelation ;
                     gr:relationSource ?src ;
                     gr:relationKind ?kind ;
                     gr:relationTarget ?dst ;
                     gr:resolutionConfidence ?conf .
            }
        }
        "#,
    );
    let find_conf = |src: &str, kind: &str, dst: &str| -> Option<String> {
        rel_rows
            .iter()
            .find(|r| r["src"] == src && r["kind"] == kind && r["dst"] == dst)
            .map(|r| r["conf"].clone())
    };
    for (src, kind, dst) in exp.expected_resolved_edges {
        assert_eq!(
            find_conf(src, kind, dst).as_deref(),
            Some("resolved"),
            "expected resolved edge ({src} -{kind}-> {dst}); rels={rel_rows:?}"
        );
    }
    for (src, kind, dst) in exp.expected_heuristic_edges {
        assert_eq!(
            find_conf(src, kind, dst).as_deref(),
            Some("heuristic"),
            "expected heuristic edge ({src} -{kind}-> {dst})"
        );
    }
    for (src, kind, dst) in exp.expected_inheritance_edges {
        assert_eq!(
            find_conf(src, kind, dst).as_deref(),
            Some("resolved"),
            "expected resolved inheritance ({src} -{kind}-> {dst})"
        );
        assert!(
            sparql_ask_triple(src, &format!("gr:{kind}"), dst),
            "expected direct triple <{src}> gr:{kind} <{dst}>"
        );
    }

    // 3. Directional Contracts + Backward-Compatible gr:communicatesVia
    for (src, pred_local, dst) in exp.expected_directional_contracts {
        if !sparql_ask_triple(src, &format!("gr:{pred_local}"), dst) {
            let actual_contracts = sparql_rows(
                repo,
                "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?s ?k ?o WHERE { GRAPH <urn:grafr:graph:actual> { { ?s gr:callsEndpoint ?o . BIND(\"callsEndpoint\" AS ?k) } UNION { ?s gr:contractKey ?o . BIND(\"contractKey\" AS ?k) } } }",
            );
            panic!(
                "expected directional contract <{src}> gr:{pred_local} <{dst}>; actual={actual_contracts:?}"
            );
        }

        let (comm_src, comm_dst) = if *pred_local == "subscribesTo" {
            (*dst, *src)
        } else {
            (*src, *dst)
        };
        assert!(
            sparql_ask_triple(comm_src, "gr:communicatesVia", comm_dst),
            "expected backward-compatible <{comm_src}> gr:communicatesVia <{comm_dst}>"
        );
    }
    for (src, dst) in exp.forbidden_contract_links {
        assert!(
            !sparql_ask_triple(src, "(gr:communicatesVia|gr:callsEndpoint)", dst),
            "forbidden contract link existed between <{src}> and <{dst}>"
        );
    }

    // 4. ExternalSymbols
    if !exp.expected_external_symbols.is_empty() {
        let ext_rows = sparql_rows(
            repo,
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?ext WHERE {
                GRAPH <urn:grafr:graph:actual> {
                    ?ext a gr:ExternalSymbol .
                }
            }
            "#,
        );
        let ext_set: BTreeSet<String> = ext_rows.into_iter().map(|r| r["ext"].clone()).collect();
        for ext in exp.expected_external_symbols {
            assert!(
                ext_set.contains(*ext),
                "missing expected ExternalSymbol '{ext}' in {ext_set:?}"
            );
        }
    }

    // 5. Test Entity Tagging & gr:verifies Traceability
    for ent in exp.expected_test_entities {
        let q = format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> ASK {{ GRAPH <urn:grafr:graph:actual> {{ ?s gr:isTestEntity true . FILTER(STR(?s) = \"{ent}\") }} }}"
        );
        let ask = repo
            .run_grafr(&["query", "--json", &q])
            .assert_success()
            .stdout_json();
        assert_eq!(
            ask["boolean"], true,
            "expected <{ent}> to carry gr:isTestEntity true"
        );
    }
    for ent in exp.expected_non_test_entities {
        let q = format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> ASK {{ GRAPH <urn:grafr:graph:actual> {{ ?s gr:isTestEntity true . FILTER(STR(?s) = \"{ent}\") }} }}"
        );
        let ask = repo
            .run_grafr(&["query", "--json", &q])
            .assert_success()
            .stdout_json();
        assert_eq!(
            ask["boolean"], false,
            "production entity <{ent}> must NOT carry gr:isTestEntity true"
        );
    }
    for (test_iri, prod_iri) in exp.expected_verifies_edges {
        assert!(
            sparql_ask_triple(test_iri, "gr:verifies", prod_iri),
            "expected <{test_iri}> gr:verifies <{prod_iri}>"
        );
    }

    // 6. Syntax-Error Resilience
    for (mod_path, sibling_iri) in exp.parse_error_surviving_siblings {
        let q = format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> ASK {{ GRAPH <urn:grafr:graph:actual> {{ ?m gr:hasParseError true . ?sib a gr:CodeEntity . FILTER(STR(?m) = \"urn:grafr:entity:{mod_path}\" && STR(?sib) = \"{sibling_iri}\") }} }}"
        );
        let ask = repo
            .run_grafr(&["query", "--json", &q])
            .assert_success()
            .stdout_json();
        assert_eq!(
            ask["boolean"], true,
            "expected parse-error module '{mod_path}' to preserve surviving sibling <{sibling_iri}>"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket02_ts_js_tsconfig_exports_barrels_inheritance_nested_routers_and_nextjs() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "pnpm-workspace.yaml",
        "packages:\n  - \"packages/*\"\n  - \"apps/*\"\n",
    );
    repo.write_file(
        "tsconfig.base.json",
        r#"{
  // Base compiler config with comments and trailing commas
  "compilerOptions": {
    "baseUrl": ".",
    "paths": {
      "@core/*": ["packages/core/src/*"],
    },
  },
}
"#,
    );
    repo.write_file(
        "packages/core/package.json",
        r#"{
  "name": "@acme/core",
  "version": "1.0.0",
  "exports": {
    ".": {
      "import": "./src/index.ts"
    },
    "./money": "./src/money.ts"
  }
}
"#,
    );
    repo.write_file(
        "packages/core/src/money.ts",
        r#"export interface CurrencyPort {
  format(cents: number): string;
}

export class MoneyFormatter implements CurrencyPort {
  format(cents: number): string {
    return `$${cents}`;
  }
}
"#,
    );
    repo.write_file("packages/core/src/index.ts", "export * from './money';\n");

    repo.write_file(
        "apps/web/package.json",
        r#"{
  "name": "@acme/web",
  "version": "1.0.0",
  "dependencies": {
    "@acme/core": "workspace:*",
    "axios": "^1.7.0",
    "express": "^4.19.0"
  }
}
"#,
    );
    repo.write_file(
        "apps/web/tsconfig.json",
        r#"{
  "extends": "../../tsconfig.base.json",
  "compilerOptions": {
    "baseUrl": "src",
    "paths": {
      "@app/*": ["features/*"]
    }
  }
}
"#,
    );

    // Cyclic barrel re-exports + named alias re-export
    repo.write_file(
        "apps/web/src/barrel_a.ts",
        "export * from './barrel_b';\nexport { MoneyFormatter as SharedFormatter } from '@acme/core/money';\n",
    );
    repo.write_file(
        "apps/web/src/barrel_b.ts",
        "export * from './barrel_a';\nexport * from './features/pricing';\n",
    );
    repo.write_file(
        "apps/web/src/features/pricing.ts",
        r#"import { CurrencyPort } from '@core/money';

export interface ExtendedCurrencyPort extends CurrencyPort {
  currencyCode(): string;
}

export class BaseCalculator {
  compute(): number {
    return 42;
  }
}

export class DiscountCalculator extends BaseCalculator implements ExtendedCurrencyPort {
  format(cents: number): string {
    return `${cents}`;
  }
  currencyCode(): string {
    return 'USD';
  }
}
"#,
    );
    repo.write_file(
        "apps/web/src/client.ts",
        r#"import axios from 'axios';
import { SharedFormatter } from './barrel_a';
import { DiscountCalculator } from '@app/pricing';

export function formatInvoice(): string {
  const fmt = new SharedFormatter();
  const calc = new DiscountCalculator();
  return fmt.format(calc.compute());
}

export async function getOrderViaGet(id: string): Promise<unknown> {
  return axios.get(`/api/v1/orders/${id}`);
}

export async function getOrderViaFetch(id: string): Promise<Response> {
  return fetch(`/api/v1/orders/${id}`);
}

export async function deleteOrderViaDelete(id: string): Promise<unknown> {
  return axios.delete(`/api/v1/orders/${id}`);
}

export async function createNextOrder(id: string): Promise<unknown> {
  return axios.post(`/api/next/orders/${id}`, {});
}
"#,
    );

    // Express nested router + method-aware routes
    repo.write_file(
        "apps/web/src/ordersRouter.ts",
        r#"import { Router } from 'express';

export const ordersRouter = Router();

export function listOrderHandler(req: any, res: any): void {
  res.json({});
}

export function deleteOrderHandler(req: any, res: any): void {
  res.json({ deleted: true });
}

ordersRouter.get('/orders/:id', listOrderHandler);
ordersRouter.delete('/orders/:id', deleteOrderHandler);
"#,
    );
    repo.write_file(
        "apps/web/src/server.ts",
        r#"import express from 'express';
import { ordersRouter } from './ordersRouter';

const app = express();
app.use('/api/v1', ordersRouter);
"#,
    );

    // Next.js App Router endpoint
    repo.write_file(
        "apps/web/src/app/(shop)/api/next/orders/[id]/route.ts",
        r#"export async function POST(): Promise<Response> {
  return new Response('ok');
}
"#,
    );

    // Test file with Vitest `it(...)` block + named test callable
    repo.write_file(
        "apps/web/src/client.test.ts",
        r#"import { formatInvoice } from './client';

export function verifyInvoiceFormat(): void {
  formatInvoice();
}

describe('invoice', () => {
  it('formats invoice', () => {
    formatInvoice();
  });
});
"#,
    );

    // Syntax-error resilience
    repo.write_file(
        "apps/web/src/broken.ts",
        "export function brokenFn(x: { return 1;\nexport function survivingTsSibling(): number { return 2; }\n",
    );

    repo.run_grafr(&["init"]).assert_success();

    assert_golden_corpus_expectations(
        repo,
        &GoldenExpectations {
            expected_modules: &[
                "pnpm-workspace.yaml",
                "tsconfig.base.json",
                "packages/core/package.json",
                "packages/core/src/money.ts",
                "apps/web/tsconfig.json",
                "apps/web/src/barrel_a.ts",
                "apps/web/src/client.ts",
                "apps/web/src/app/(shop)/api/next/orders/[id]/route.ts",
            ],
            expected_resolved_edges: &[
                (
                    "urn:grafr:entity:apps/web/src/client.ts#formatInvoice",
                    "calls",
                    "urn:grafr:entity:packages/core/src/money.ts#MoneyFormatter::format",
                ),
                (
                    "urn:grafr:entity:apps/web/src/client.ts#formatInvoice",
                    "dependsOn",
                    "urn:grafr:entity:apps/web/src/features/pricing.ts#DiscountCalculator",
                ),
            ],
            expected_heuristic_edges: &[],
            expected_inheritance_edges: &[
                (
                    "urn:grafr:entity:packages/core/src/money.ts#MoneyFormatter",
                    "implements",
                    "urn:grafr:entity:packages/core/src/money.ts#CurrencyPort",
                ),
                (
                    "urn:grafr:entity:apps/web/src/features/pricing.ts#ExtendedCurrencyPort",
                    "extends",
                    "urn:grafr:entity:packages/core/src/money.ts#CurrencyPort",
                ),
                (
                    "urn:grafr:entity:apps/web/src/features/pricing.ts#DiscountCalculator",
                    "extends",
                    "urn:grafr:entity:apps/web/src/features/pricing.ts#BaseCalculator",
                ),
                (
                    "urn:grafr:entity:apps/web/src/features/pricing.ts#DiscountCalculator",
                    "implements",
                    "urn:grafr:entity:apps/web/src/features/pricing.ts#ExtendedCurrencyPort",
                ),
            ],
            expected_directional_contracts: &[
                (
                    "urn:grafr:entity:apps/web/src/client.ts#getOrderViaGet",
                    "callsEndpoint",
                    "urn:grafr:entity:apps/web/src/ordersRouter.ts#listOrderHandler",
                ),
                (
                    "urn:grafr:entity:apps/web/src/client.ts#getOrderViaFetch",
                    "callsEndpoint",
                    "urn:grafr:entity:apps/web/src/ordersRouter.ts#listOrderHandler",
                ),
                (
                    "urn:grafr:entity:apps/web/src/client.ts#deleteOrderViaDelete",
                    "callsEndpoint",
                    "urn:grafr:entity:apps/web/src/ordersRouter.ts#deleteOrderHandler",
                ),
                (
                    "urn:grafr:entity:apps/web/src/client.ts#createNextOrder",
                    "callsEndpoint",
                    "urn:grafr:entity:apps/web/src/app/%28shop%29/api/next/orders/%5Bid%5D/route.ts#POST",
                ),
            ],
            forbidden_contract_links: &[
                (
                    "urn:grafr:entity:apps/web/src/client.ts#getOrderViaGet",
                    "urn:grafr:entity:apps/web/src/ordersRouter.ts#deleteOrderHandler",
                ),
                (
                    "urn:grafr:entity:apps/web/src/client.ts#deleteOrderViaDelete",
                    "urn:grafr:entity:apps/web/src/ordersRouter.ts#listOrderHandler",
                ),
            ],
            expected_external_symbols: &[
                "urn:grafr:ext:npm:axios#get",
                "urn:grafr:ext:npm:express#Router",
            ],
            expected_test_entities: &[
                "urn:grafr:entity:apps/web/src/client.test.ts",
                "urn:grafr:entity:apps/web/src/client.test.ts#verifyInvoiceFormat",
            ],
            expected_non_test_entities: &[
                "urn:grafr:entity:apps/web/src/client.ts",
                "urn:grafr:entity:apps/web/src/client.ts#formatInvoice",
            ],
            expected_verifies_edges: &[
                (
                    "urn:grafr:entity:apps/web/src/client.test.ts#verifyInvoiceFormat",
                    "urn:grafr:entity:apps/web/src/client.ts#formatInvoice",
                ),
                (
                    "urn:grafr:entity:apps/web/src/client.test.ts",
                    "urn:grafr:entity:apps/web/src/client.ts#formatInvoice",
                ),
            ],
            parse_error_surviving_siblings: &[(
                "apps/web/src/broken.ts",
                "urn:grafr:entity:apps/web/src/broken.ts#survivingTsSibling",
            )],
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ticket02_rust_and_python_reexports_inheritance_nested_routers_directional_contracts_and_verifies()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "ticket02-rust"
version = "0.1.0"
edition = "2024"

[dependencies]
axum = "0.8"
actix-web = "4"
sqlx = "0.8"
reqwest = "0.12"
rdkafka = "0.37"
"#,
    );
    repo.write_file(
        "src/traits.rs",
        r#"pub trait LedgerPort {
    fn post_entry(&self, amount: i64) -> bool;
}

pub trait AuditablePort: LedgerPort {
    fn audit_tag(&self) -> &'static str;
}
"#,
    );
    repo.write_file(
        "src/ledger.rs",
        r#"use crate::traits::{AuditablePort, LedgerPort};

pub struct LedgerEngine;

impl LedgerPort for LedgerEngine {
    fn post_entry(&self, _amount: i64) -> bool {
        true
    }
}

impl AuditablePort for LedgerEngine {
    fn audit_tag(&self) -> &'static str {
        "ledger"
    }
}

pub fn publish_settlement(producer: &rdkafka::FutureProducer, id: &str) {
    let _ = (producer, id);
    let _sql = "INSERT INTO settlements (id) VALUES ($1)";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ledger_post() {
        let eng = LedgerEngine;
        assert!(eng.post_entry(10));
    }
}
"#,
    );
    // Cyclic `pub use` re-exports
    repo.write_file(
        "src/facade_a.rs",
        "pub use crate::facade_b::*;\npub use crate::ledger::LedgerEngine as EngineAlias;\n",
    );
    repo.write_file("src/facade_b.rs", "pub use crate::facade_a::*;\n");
    repo.write_file(
        "src/api.rs",
        r#"use axum::{Router, routing::{get, delete}};
use actix_web::web;
use crate::facade_a::EngineAlias;
use crate::traits::LedgerPort;

pub async fn get_settlement() -> &'static str {
    let eng = EngineAlias;
    let _ = eng.post_entry(1);
    "ok"
}

pub async fn delete_settlement() -> &'static str {
    "deleted"
}

#[actix_web::get("/invoices/{id}")]
pub async fn get_invoice() -> &'static str {
    "inv"
}

pub fn build_app_router() -> Router {
    let nested = Router::new()
        .route("/settlements/{id}", get(get_settlement).delete(delete_settlement));
    Router::new().nest("/api/v1", nested)
}

pub fn configure_actix(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/api/v2").service(get_invoice));
}
"#,
    );
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod facade_a;\npub mod facade_b;\npub mod ledger;\npub mod traits;\npub mod wip_broken;\n",
    );
    repo.write_file(
        "src/wip_broken.rs",
        "pub fn broken_rust(x: {\npub fn surviving_rust_fn() -> bool { true }\n",
    );

    // SQL DDL
    repo.write_file(
        "db/schema.sql",
        "CREATE TABLE settlements (id TEXT PRIMARY KEY);\n",
    );

    // Python package with __init__.py & __all__, Protocol/ABC inheritance, FastAPI & Flask nested routers
    repo.write_file(
        "worker/pyproject.toml",
        "[project]\nname = \"py-worker\"\nversion = \"0.1.0\"\ndependencies = [\"fastapi\", \"flask\", \"httpx\", \"celery\"]\n",
    );
    repo.write_file("worker/pkg/__init__.py", "from .sub import PublicService, ConcreteService\n__all__ = [\"PublicService\", \"ConcreteService\"]\n");
    repo.write_file(
        "worker/pkg/sub/__init__.py",
        "from .impl import ServiceProto as PublicService, ConcreteService\n",
    );
    repo.write_file(
        "worker/pkg/sub/impl.py",
        r#"from typing import Protocol

class ServiceProto(Protocol):
    def execute(self) -> int: ...

class ConcreteService(ServiceProto):
    def execute(self) -> int:
        return 1

class ExtendedService(ConcreteService):
    def execute(self) -> int:
        return 2
"#,
    );
    repo.write_file(
        "worker/routes.py",
        r#"from fastapi import APIRouter, FastAPI
from flask import Blueprint
import httpx
from celery import shared_task
from pkg import PublicService, ConcreteService

app = FastAPI()
v1_router = APIRouter(prefix="/v1")
bp = Blueprint("health", __name__, url_prefix="/bp")

@v1_router.get("/settlements/{sid}")
def proxy_get_settlement(sid: str):
    svc = ConcreteService()
    svc.execute()
    return httpx.get(f"/api/v1/settlements/{sid}")

@v1_router.get("/invoices/{iid}")
def proxy_get_invoice(iid: str):
    return httpx.get(f"/api/v2/invoices/{iid}")

@bp.route("/ping", methods=["GET"])
def flask_ping():
    return "pong"

app.include_router(v1_router, prefix="/api")

def read_settlements(cursor, proto: PublicService):
    proto.execute()
    cursor.execute("SELECT id FROM settlements")

@shared_task(name="events.settlement.done")
def on_settlement_done(evt: dict):
    pass
"#,
    );
    repo.write_file(
        "worker/test_ledger.py",
        r#"from routes import read_settlements
from pkg import ConcreteService

def test_settlement_flow():
    read_settlements(None, ConcreteService())
"#,
    );
    // Rust publisher on same topic `events.settlement.done`
    repo.write_file(
        "src/events.rs",
        r#"pub fn emit_settlement_done(producer: &rdkafka::FutureProducer) {
    producer.publish("events.settlement.done", "{}");
}
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    assert_golden_corpus_expectations(
        repo,
        &GoldenExpectations {
            expected_modules: &[
                "src/traits.rs",
                "src/ledger.rs",
                "src/api.rs",
                "src/events.rs",
                "worker/pkg/__init__.py",
                "worker/pkg/sub/impl.py",
                "worker/routes.py",
                "worker/test_ledger.py",
                "db/schema.sql",
            ],
            expected_resolved_edges: &[
                // Rust `pub use` transitive alias resolution
                (
                    "urn:grafr:entity:src/api.rs#get_settlement",
                    "dependsOn",
                    "urn:grafr:entity:src/ledger.rs#LedgerEngine",
                ),
                // Python `__init__.py` transitive re-export resolution
                (
                    "urn:grafr:entity:worker/routes.py#proxy_get_settlement",
                    "calls",
                    "urn:grafr:entity:worker/pkg/sub/impl.py#ConcreteService::execute",
                ),
            ],
            expected_heuristic_edges: &[],
            expected_inheritance_edges: &[
                // Rust `impl Trait for Type` & trait supertrait
                (
                    "urn:grafr:entity:src/ledger.rs#LedgerEngine",
                    "implements",
                    "urn:grafr:entity:src/traits.rs#LedgerPort",
                ),
                (
                    "urn:grafr:entity:src/traits.rs#AuditablePort",
                    "extends",
                    "urn:grafr:entity:src/traits.rs#LedgerPort",
                ),
                // Python `Protocol` -> `implements`, concrete base -> `extends`
                (
                    "urn:grafr:entity:worker/pkg/sub/impl.py#ConcreteService",
                    "implements",
                    "urn:grafr:entity:worker/pkg/sub/impl.py#ServiceProto",
                ),
                (
                    "urn:grafr:entity:worker/pkg/sub/impl.py#ExtendedService",
                    "extends",
                    "urn:grafr:entity:worker/pkg/sub/impl.py#ConcreteService",
                ),
            ],
            expected_directional_contracts: &[
                // Python httpx.get -> Rust Axum .nest("/api/v1") & Actix web::scope("/api/v2")
                (
                    "urn:grafr:entity:worker/routes.py#proxy_get_settlement",
                    "callsEndpoint",
                    "urn:grafr:entity:src/api.rs#get_settlement",
                ),
                (
                    "urn:grafr:entity:worker/routes.py#proxy_get_invoice",
                    "callsEndpoint",
                    "urn:grafr:entity:src/api.rs#get_invoice",
                ),
                // SQL directional readsFrom / writesTo
                (
                    "urn:grafr:entity:worker/routes.py#read_settlements",
                    "readsFrom",
                    "urn:grafr:entity:db/schema.sql#settlements",
                ),
                (
                    "urn:grafr:entity:src/ledger.rs#publish_settlement",
                    "writesTo",
                    "urn:grafr:entity:db/schema.sql#settlements",
                ),
                // Event directional publishesTo / subscribesTo
                (
                    "urn:grafr:entity:src/events.rs#emit_settlement_done",
                    "publishesTo",
                    "urn:grafr:entity:worker/routes.py#on_settlement_done",
                ),
                (
                    "urn:grafr:entity:worker/routes.py#on_settlement_done",
                    "subscribesTo",
                    "urn:grafr:entity:src/events.rs#emit_settlement_done",
                ),
            ],
            forbidden_contract_links: &[(
                "urn:grafr:entity:worker/routes.py#proxy_get_settlement",
                "urn:grafr:entity:src/api.rs#delete_settlement",
            )],
            expected_external_symbols: &[],
            expected_test_entities: &[
                "urn:grafr:entity:src/ledger.rs#tests::test_ledger_post",
                "urn:grafr:entity:worker/test_ledger.py",
                "urn:grafr:entity:worker/test_ledger.py#test_settlement_flow",
            ],
            expected_non_test_entities: &[
                "urn:grafr:entity:src/ledger.rs#LedgerEngine",
                "urn:grafr:entity:src/ledger.rs#LedgerEngine::post_entry",
                "urn:grafr:entity:worker/routes.py#read_settlements",
            ],
            expected_verifies_edges: &[
                (
                    "urn:grafr:entity:src/ledger.rs#tests::test_ledger_post",
                    "urn:grafr:entity:src/ledger.rs#LedgerEngine::post_entry",
                ),
                (
                    "urn:grafr:entity:worker/test_ledger.py#test_settlement_flow",
                    "urn:grafr:entity:worker/routes.py#read_settlements",
                ),
            ],
            parse_error_surviving_siblings: &[(
                "src/wip_broken.rs",
                "urn:grafr:entity:src/wip_broken.rs#surviving_rust_fn",
            )],
        },
    );

    // Also verify Flask Blueprint `url_prefix="/bp"` + `@bp.route("/ping")` emitted `http:GET:/bp/ping`
    let bp_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:worker/routes.py#flask_ping> a gr:Endpoint ;
                        gr:contractKey "http:GET:/bp/ping" .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(
        bp_ask["boolean"], true,
        "expected Flask Blueprint prefix on flask_ping"
    );

    // Verify inline #[cfg(test)] entity is excluded from default enrichment (`!include_tests`)
    // while production LedgerEngine remains included!
    let secrets = InMemorySecretStore::new();
    let client = DaemonClient::for_worktree(repo.path());
    let backend = SemanticBackend::Daemon {
        client: &client,
        daemon_exe: ws.grafr_bin(),
    };
    let dry_no_tests = run_enrichment(
        repo.path(),
        &backend,
        &EnrichOptions {
            dry_run: true,
            include_tests: false,
            ..EnrichOptions::default()
        },
        &secrets,
        None,
    )
    .await
    .expect("dry-run enrich without tests");
    let dry_with_tests = run_enrichment(
        repo.path(),
        &backend,
        &EnrichOptions {
            dry_run: true,
            include_tests: true,
            ..EnrichOptions::default()
        },
        &secrets,
        None,
    )
    .await
    .expect("dry-run enrich with tests");
    assert!(
        dry_no_tests.skipped_test_entities >= 2,
        "expected inline #[cfg(test)] and test_ledger.py entities skipped when include_tests=false: {dry_no_tests:?}"
    );
    assert!(
        dry_with_tests.entities_count > dry_no_tests.entities_count,
        "expected include_tests=true to expose test entities"
    );
}
