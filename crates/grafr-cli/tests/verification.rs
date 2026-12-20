use grafr_test_support::TestWorkspace;
use oxrdf::{NamedOrBlankNode, Term};
use oxttl::TurtleParser;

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

#[test]
fn circular_module_invariant_enforces_strictly_over_resolved_relations_and_ignores_heuristic_by_default()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();

    // `grafr shapes list --json` inspects active shape files and built-in templates.
    let initial_list = repo
        .run_grafr(&["shapes", "list", "--json"])
        .assert_success()
        .stdout_json();
    let builtin_ids: Vec<&str> = initial_list["builtin_templates"]
        .as_array()
        .expect("builtin_templates array")
        .iter()
        .map(|t| t["id"].as_str().expect("template id"))
        .collect();
    assert!(builtin_ids.contains(&"no-circular-modules"));
    assert!(builtin_ids.contains(&"forbid-dependency"));
    assert!(builtin_ids.contains(&"require-endpoint-concept"));

    // Install built-in zero-blank-identifier circular module dependency invariant template.
    let installed = repo
        .run_grafr(&["shapes", "add-template", "no-circular-modules", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        installed["shape_iri"],
        "https://grafr.dev/ontology/core#NoCircularModulesShape"
    );

    let shapes_raw = repo.read_file(".grafr/shapes/architecture.shacl.ttl");
    let shapes_triples =
        assert_zero_blank_nodes_in_turtle("shapes/architecture.shacl.ttl", &shapes_raw);
    assert!(
        shapes_triples.len() >= 14,
        "expected starter + circular module SHACL triples"
    );

    // Commit initialized Governance Artifacts as clean `HEAD` baseline.
    repo.git_commit_all("chore: initialize grafr with circular module architectural invariant");

    // Clean repository passes headless `grafr verify --ci`.
    let clean_report = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(clean_report["passed"], true);
    assert_eq!(clean_report["semantic_gate"]["passed"], true);

    // Case 1: One leg of a 2-module cycle is `Resolved`, the return leg is `Heuristic`.
    // Even if a convenience direct `gr:dependsOn` edge was emitted alongside the heuristic
    // `gr:StructuralRelation`, default verification MUST strip the heuristic dependency and pass.
    repo.write_file(
        "fixtures/heuristic_cycle.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .

<urn:grafr:entity:src/billing.rs> a gr:Module ;
    gr:repoPath "src/billing.rs" ;
    gr:dependsOn <urn:grafr:entity:src/orders.rs> .

<urn:grafr:entity:src/orders.rs> a gr:Module ;
    gr:repoPath "src/orders.rs" ;
    gr:dependsOn <urn:grafr:entity:src/billing.rs> .

<urn:grafr:relation:billing_to_orders> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/billing.rs> ;
    gr:relationTarget <urn:grafr:entity:src/orders.rs> ;
    gr:relationKind "dependsOn" ;
    gr:resolutionConfidence "resolved" .

<urn:grafr:relation:orders_to_billing_guess> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/orders.rs> ;
    gr:relationTarget <urn:grafr:entity:src/billing.rs> ;
    gr:relationKind "calls" ;
    gr:resolutionConfidence "heuristic" .
"#,
    );

    let default_verify = repo
        .run_grafr(&[
            "verify",
            "--actual-ttl",
            "fixtures/heuristic_cycle.ttl",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(default_verify["passed"], true);
    assert_eq!(default_verify["semantic_gate"]["passed"], true);
    assert_eq!(
        default_verify["semantic_gate"]["filtered_heuristic_relations"],
        1
    );
    assert_eq!(
        default_verify["semantic_gate"]["violations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Explicitly opting into `--include-heuristic` surfaces the cycle and fails verification.
    let heuristic_included = repo
        .run_grafr(&[
            "verify",
            "--actual-ttl",
            "fixtures/heuristic_cycle.ttl",
            "--include-heuristic",
            "--json",
        ])
        .assert_failure()
        .stdout_json();
    assert_eq!(heuristic_included["passed"], false);
    assert_eq!(heuristic_included["semantic_gate"]["passed"], false);
    let heuristic_violations = heuristic_included["semantic_gate"]["violations"]
        .as_array()
        .expect("violations array");
    let focus_nodes: Vec<&str> = heuristic_violations
        .iter()
        .map(|v| v["focus_node"].as_str().expect("focus_node"))
        .collect();
    assert!(
        focus_nodes
            .iter()
            .any(|n| n.contains("urn:grafr:entity:src/billing.rs"))
    );
    assert!(
        focus_nodes
            .iter()
            .any(|n| n.contains("urn:grafr:entity:src/orders.rs"))
    );

    // Case 2: Both legs of the cycle are `Resolved` callable-to-callable relations across modules.
    // Default `grafr verify --ci` MUST detect the resolved cross-module cycle and exit non-zero.
    repo.write_file(
        "fixtures/resolved_cycle.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .

<urn:grafr:entity:src/billing.rs> a gr:Module ;
    gr:defines <urn:grafr:entity:src/billing.rs#charge> .

<urn:grafr:entity:src/billing.rs#charge> a gr:Callable .

<urn:grafr:entity:src/orders.rs> a gr:Module ;
    gr:defines <urn:grafr:entity:src/orders.rs#place_order> .

<urn:grafr:entity:src/orders.rs#place_order> a gr:Callable .

<urn:grafr:relation:r1> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/billing.rs#charge> ;
    gr:relationTarget <urn:grafr:entity:src/orders.rs#place_order> ;
    gr:relationKind "calls" ;
    gr:resolutionConfidence "resolved" .

<urn:grafr:relation:r2> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/orders.rs#place_order> ;
    gr:relationTarget <urn:grafr:entity:src/billing.rs#charge> ;
    gr:relationKind "calls" ;
    gr:resolutionConfidence "resolved" .
"#,
    );

    let resolved_cycle = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--actual-ttl",
            "fixtures/resolved_cycle.ttl",
            "--json",
        ])
        .assert_failure()
        .stdout_json();
    assert_eq!(resolved_cycle["passed"], false);
    assert_eq!(resolved_cycle["semantic_gate"]["passed"], false);
    assert!(
        resolved_cycle["semantic_gate"]["violations"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );
}

#[test]
fn layer_and_external_package_dependency_templates_generate_zero_blank_node_shapes_and_enforce_boundaries()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();

    // 1. Forbid `src/domain` -> `src/infra`.
    let layer_rule = repo
        .run_grafr(&[
            "shapes",
            "add-template",
            "forbid-dependency",
            "--from",
            "src/domain",
            "--to",
            "src/infra",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let layer_shape_iri = layer_rule["shape_iri"]
        .as_str()
        .expect("layer shape_iri")
        .to_string();

    // 2. Forbid `src/domain` -> External Symbol package `sqlx`.
    let ext_rule = repo
        .run_grafr(&[
            "shapes",
            "add-template",
            "forbid-dependency",
            "--from",
            "src/domain",
            "--to-external",
            "sqlx",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let ext_shape_iri = ext_rule["shape_iri"]
        .as_str()
        .expect("ext shape_iri")
        .to_string();
    assert_ne!(
        layer_shape_iri, ext_shape_iri,
        "distinct forbid-dependency templates must mint distinct deterministic shape IRIs"
    );

    let shapes_raw = repo.read_file(".grafr/shapes/architecture.shacl.ttl");
    assert_zero_blank_nodes_in_turtle("shapes/architecture.shacl.ttl", &shapes_raw);

    let listed = repo
        .run_grafr(&["shapes", "list", "--json"])
        .assert_success()
        .stdout_json();
    let listed_shapes: Vec<&str> = listed["files"][0]["node_shapes"]
        .as_array()
        .expect("node_shapes")
        .iter()
        .map(|v| v.as_str().expect("shape iri"))
        .collect();
    assert!(listed_shapes.contains(&layer_shape_iri.as_str()));
    assert!(listed_shapes.contains(&ext_shape_iri.as_str()));

    repo.git_commit_all("chore: add domain layer and external package invariants");

    // Case A: Allowed cross-layer & external relations + Heuristic-only forbidden relations pass by default.
    repo.write_file(
        "fixtures/allowed_and_heuristic.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .

<urn:grafr:entity:src/app/handler.rs> a gr:Module ;
    gr:dependsOn <urn:grafr:entity:src/domain/order.rs> .

<urn:grafr:entity:src/domain/order.rs> a gr:Module ;
    gr:defines <urn:grafr:entity:src/domain/order.rs#save> .

<urn:grafr:entity:src/domain/order.rs#save> a gr:Callable .

<urn:grafr:entity:src/domain_events/bus.rs> a gr:Module ;
    gr:dependsOn <urn:grafr:entity:src/infra/pg_repo.rs> .

<urn:grafr:entity:src/infra/pg_repo.rs> a gr:Module ;
    gr:defines <urn:grafr:entity:src/infra/pg_repo.rs#insert> ;
    gr:dependsOn <urn:grafr:ext:cargo:sqlx#PgPool> .

<urn:grafr:entity:src/infra/pg_repo.rs#insert> a gr:Callable .
<urn:grafr:ext:cargo:sqlx#PgPool> a gr:ExternalSymbol .
<urn:grafr:ext:cargo:sqlx-types#Decimal> a gr:ExternalSymbol .

<urn:grafr:relation:domain_to_sqlx_types> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/domain/order.rs#save> ;
    gr:relationTarget <urn:grafr:ext:cargo:sqlx-types#Decimal> ;
    gr:relationKind "dependsOn" ;
    gr:resolutionConfidence "resolved" .

<urn:grafr:relation:heuristic_domain_to_infra> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/domain/order.rs#save> ;
    gr:relationTarget <urn:grafr:entity:src/infra/pg_repo.rs#insert> ;
    gr:relationKind "calls" ;
    gr:resolutionConfidence "heuristic" .

<urn:grafr:relation:heuristic_domain_to_sqlx> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/domain/order.rs#save> ;
    gr:relationTarget <urn:grafr:ext:cargo:sqlx#PgPool> ;
    gr:relationKind "dependsOn" ;
    gr:resolutionConfidence "heuristic" .
"#,
    );

    repo.run_grafr(&[
        "verify",
        "--actual-ttl",
        "fixtures/allowed_and_heuristic.ttl",
        "--json",
    ])
    .assert_success();

    // With `--include-heuristic`, the heuristic edges from `src/domain` fail verification.
    repo.run_grafr(&[
        "verify",
        "--actual-ttl",
        "fixtures/allowed_and_heuristic.ttl",
        "--include-heuristic",
        "--json",
    ])
    .assert_failure();

    // Case B: Resolved dependency from `src/domain` to `src/infra` fails verification.
    repo.write_file(
        "fixtures/domain_to_infra_violation.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .

<urn:grafr:entity:src/domain/order.rs> a gr:Module ;
    gr:defines <urn:grafr:entity:src/domain/order.rs#save> .
<urn:grafr:entity:src/domain/order.rs#save> a gr:Callable .

<urn:grafr:entity:src/infra/pg_repo.rs> a gr:Module ;
    gr:defines <urn:grafr:entity:src/infra/pg_repo.rs#insert> .
<urn:grafr:entity:src/infra/pg_repo.rs#insert> a gr:Callable .

<urn:grafr:relation:bad_layer_dep> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/domain/order.rs#save> ;
    gr:relationTarget <urn:grafr:entity:src/infra/pg_repo.rs#insert> ;
    gr:relationKind "calls" ;
    gr:resolutionConfidence "resolved" .
"#,
    );

    let layer_fail = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--actual-ttl",
            "fixtures/domain_to_infra_violation.ttl",
            "--json",
        ])
        .assert_failure()
        .stdout_json();
    let layer_violations = layer_fail["semantic_gate"]["violations"]
        .as_array()
        .expect("layer violations");
    assert!(
        layer_violations.iter().any(|v| v["focus_node"]
            .as_str()
            .unwrap_or_default()
            .contains("urn:grafr:entity:src/domain/order.rs")),
        "expected focus_node in src/domain/order.rs, got {layer_violations:?}"
    );

    // Case C: Resolved dependency from `src/domain` to External Symbol package `sqlx` fails verification.
    repo.write_file(
        "fixtures/domain_to_sqlx_violation.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .

<urn:grafr:entity:src/domain/order.rs> a gr:Module ;
    gr:defines <urn:grafr:entity:src/domain/order.rs#query> .
<urn:grafr:entity:src/domain/order.rs#query> a gr:Callable .
<urn:grafr:ext:cargo:sqlx#PgPool> a gr:ExternalSymbol .

<urn:grafr:relation:bad_ext_dep> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/domain/order.rs#query> ;
    gr:relationTarget <urn:grafr:ext:cargo:sqlx#PgPool> ;
    gr:relationKind "dependsOn" ;
    gr:resolutionConfidence "resolved" .
"#,
    );

    let ext_fail = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--actual-ttl",
            "fixtures/domain_to_sqlx_violation.ttl",
            "--json",
        ])
        .assert_failure()
        .stdout_json();
    let ext_violations = ext_fail["semantic_gate"]["violations"]
        .as_array()
        .expect("external package violations");
    assert!(
        ext_violations.iter().any(|v| v["focus_node"]
            .as_str()
            .unwrap_or_default()
            .contains("urn:grafr:entity:src/domain/order.rs")),
        "expected focus_node in src/domain/order.rs, got {ext_violations:?}"
    );
}

#[test]
fn public_endpoint_invariant_requires_curated_domain_concept_semantic_binding() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();

    let installed = repo
        .run_grafr(&[
            "shapes",
            "add-template",
            "require-endpoint-concept",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(
        installed["shape_iri"],
        "https://grafr.dev/ontology/core#PublicEndpointCuratedConceptShape"
    );

    let shapes_raw = repo.read_file(".grafr/shapes/architecture.shacl.ttl");
    assert_zero_blank_nodes_in_turtle("shapes/architecture.shacl.ttl", &shapes_raw);
    repo.git_commit_all("chore: require curated domain concepts on public endpoints");

    repo.write_file(
        "fixtures/endpoints.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .

<urn:grafr:entity:src/api/orders.rs> a gr:Module ;
    gr:defines <urn:grafr:entity:src/api/orders.rs#create_order> ,
               <urn:grafr:entity:src/api/orders.rs#cancel_order> ,
               <urn:grafr:entity:src/api/orders.rs#health_probe> .

<urn:grafr:entity:src/api/orders.rs#create_order> a gr:Endpoint .

<urn:grafr:entity:src/api/orders.rs#cancel_order> a gr:Endpoint ;
    gr:visibility "public" .

<urn:grafr:entity:src/api/orders.rs#health_probe> a gr:Endpoint ;
    gr:visibility "private" .
"#,
    );

    // 1. Unbound public endpoints fail verification, while private endpoint is ignored.
    let unbound_res = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--actual-ttl",
            "fixtures/endpoints.ttl",
            "--json",
        ])
        .assert_failure()
        .stdout_json();
    let unbound_foci: Vec<&str> = unbound_res["semantic_gate"]["violations"]
        .as_array()
        .expect("violations")
        .iter()
        .map(|v| v["focus_node"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(unbound_foci.len(), 2, "got violations: {unbound_foci:?}");
    assert!(unbound_foci.iter().any(|n| n.contains("#create_order")));
    assert!(unbound_foci.iter().any(|n| n.contains("#cancel_order")));
    assert!(!unbound_foci.iter().any(|n| n.contains("#health_probe")));

    // 2. Adding `Inferred` Domain Concept & `Inferred` Semantic Bindings must STILL fail.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:order-management> a skos:Concept ;
                    skos:prefLabel "Order Management" ;
                    gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:ep_create> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/api/orders.rs#create_order> ;
                    gr:boundConcept <urn:grafr:concept:order-management> ;
                    gr:interfaceFingerprint "blake3:1111" ;
                    gr:curationState "inferred" .
                <urn:grafr:binding:ep_cancel> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/api/orders.rs#cancel_order> ;
                    gr:boundConcept <urn:grafr:concept:order-management> ;
                    gr:interfaceFingerprint "blake3:2222" ;
                    gr:curationState "inferred" .
            }
        }
        "#,
    ])
    .assert_success();

    repo.run_grafr(&[
        "verify",
        "--ci",
        "--actual-ttl",
        "fixtures/endpoints.ttl",
        "--json",
    ])
    .assert_failure();

    // 3. Promoting both the SKOS Domain Concept and the Semantic Bindings to `curated` passes verification!
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        DELETE {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:order-management> gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:ep_create> gr:curationState "inferred" .
                <urn:grafr:binding:ep_cancel> gr:curationState "inferred" .
            }
        }
        INSERT {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:order-management> gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:ep_create> gr:curationState "curated" .
                <urn:grafr:binding:ep_cancel> gr:curationState "curated" .
            }
        }
        WHERE {}
        "#,
    ])
    .assert_success();

    let curated_res = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--actual-ttl",
            "fixtures/endpoints.ttl",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(curated_res["passed"], true);
    assert_eq!(curated_res["semantic_gate"]["passed"], true);
    assert_eq!(
        curated_res["semantic_gate"]["violations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn governance_artifact_integrity_blocks_tampering_allows_realized_by_bindings_and_honors_baseline_and_override()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();

    // Before `.grafr/` is committed to `HEAD`, uncommitted Governance Artifacts fail verification
    // unless `--allow-governance-edits` is explicitly supplied by a human.
    let uncommitted_fail = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(uncommitted_fail["governance"]["passed"], false);

    let override_uncommitted = repo
        .run_grafr(&["verify", "--allow-governance-edits", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(override_uncommitted["passed"], true);
    assert_eq!(
        override_uncommitted["governance"]["allow_governance_edits"],
        true
    );

    // Author an active Change Plan in `.grafr/desired.trig` and commit all Governance Artifacts on `main`.
    repo.write_file("src/billing/refund.rs", "pub struct RefundService;\n");
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:require-entity:refund> a gr:RequireEntity ;
                    gr:targetEntity <urn:grafr:entity:src/billing/refund.rs#RefundService> ;
                    gr:intentPrompt "Implement RefundService::issue_refund" .
                <urn:grafr:plan:forbid-relation:legacy> a gr:ForbidRelation ;
                    gr:relationSource <urn:grafr:entity:src/billing/refund.rs> ;
                    gr:relationTarget <urn:grafr:entity:src/billing/legacy.rs> ;
                    gr:intentPrompt "Remove direct legacy billing call" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all("chore: commit governance baseline with active change plan");

    // Clean committed baseline passes `grafr verify --ci`.
    repo.run_grafr(&["verify", "--ci", "--json"])
        .assert_success();

    // 1. Tampering with `.grafr/ontology.ttl` (even when `git add`-staged!) fails immediately.
    let orig_ontology = repo.read_file(".grafr/ontology.ttl");
    repo.write_file(
        ".grafr/ontology.ttl",
        format!("{orig_ontology}\n<https://grafr.dev/ontology/core#Injected> a <http://www.w3.org/2002/07/owl#Class> .\n"),
    );
    repo.git(&["add", ".grafr/ontology.ttl"]).assert_success();
    let ont_tamper = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(ont_tamper["governance"]["passed"], false);
    assert_eq!(ont_tamper["semantic_gate"]["skipped"], true);
    assert!(
        ont_tamper["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/ontology.ttl")
    );
    repo.git(&["checkout", "HEAD", "--", ".grafr/ontology.ttl"])
        .assert_success();

    // 2. Modifying or adding untracked files in `.grafr/shapes/` fails immediately.
    repo.write_file(
        ".grafr/shapes/rogue.ttl",
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n",
    );
    let shape_add_tamper = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert!(
        shape_add_tamper["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/shapes/rogue.ttl")
    );
    std::fs::remove_file(repo.path().join(".grafr/shapes/rogue.ttl")).unwrap();

    std::fs::remove_file(repo.path().join(".grafr/shapes/architecture.shacl.ttl")).unwrap();
    let shape_del_tamper = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert!(
        shape_del_tamper["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/shapes/architecture.shacl.ttl")
    );
    repo.git(&[
        "checkout",
        "HEAD",
        "--",
        ".grafr/shapes/architecture.shacl.ttl",
    ])
    .assert_success();

    // 3. Modifying `.grafr/config.toml` fails unless `--allow-governance-edits` is passed.
    let orig_cfg = repo.read_file(".grafr/config.toml");
    repo.write_file(
        ".grafr/config.toml",
        orig_cfg.replace("preferred_port = 7878", "preferred_port = 7999"),
    );
    let cfg_tamper = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert!(
        cfg_tamper["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/config.toml")
    );
    repo.run_grafr(&["verify", "--allow-governance-edits", "--json"])
        .assert_success();
    repo.write_file(".grafr/config.toml", &orig_cfg);

    // 4. `.grafr/desired.trig`: adding an authorized `gr:realizedBy` binding on an existing
    // `gr:RequireEntity` operation is PERMITTED without `--allow-governance-edits`!
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:require-entity:refund> gr:realizedBy <urn:grafr:entity:src/billing/refund.rs#RefundService> .
            }
        }
        "#,
    ])
    .assert_success();

    let realized_ok = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(realized_ok["passed"], true);
    assert_eq!(realized_ok["governance"]["passed"], true);
    assert_eq!(realized_ok["governance"]["authorized_realized_by_count"], 1);

    // 5. Deleting a requirement from `.grafr/desired.trig` or attaching `gr:realizedBy` to a
    // non-`RequireEntity` subject MUST fail immediately!
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        DELETE DATA {
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:forbid-relation:legacy> a gr:ForbidRelation ;
                    gr:relationSource <urn:grafr:entity:src/billing/refund.rs> ;
                    gr:relationTarget <urn:grafr:entity:src/billing/legacy.rs> ;
                    gr:intentPrompt "Remove direct legacy billing call" .
            }
        }
        "#,
    ])
    .assert_success();
    let plan_delete_tamper = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert!(
        plan_delete_tamper["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/desired.trig")
    );

    repo.git(&["checkout", "HEAD", "--", ".grafr/desired.trig"])
        .assert_success();
    repo.run_grafr(&["init"]).assert_success(); // reload daemon cache from restored desired.trig
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:forbid-relation:legacy> gr:realizedBy <urn:grafr:entity:src/billing/refund.rs#RefundService> .
            }
        }
        "#,
    ])
    .assert_success();
    repo.run_grafr(&["verify", "--ci", "--json"])
        .assert_failure();
    repo.git(&["checkout", "HEAD", "--", ".grafr/desired.trig"])
        .assert_success();

    // 6. `--baseline main` catches committed Governance Artifact edits on a feature branch!
    repo.git(&["checkout", "-b", "feat/agent-tamper"])
        .assert_success();
    repo.write_file(
        ".grafr/shapes/architecture.shacl.ttl",
        "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
    );
    repo.git_commit_all("agent: secretly wipe shacl invariants");

    // Against branch `HEAD` there are no uncommitted working-tree edits, so `--baseline main` is what catches PR branch tampering.
    let pr_baseline_tamper = repo
        .run_grafr(&["verify", "--ci", "--baseline", "main", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(pr_baseline_tamper["governance"]["passed"], false);
    assert!(
        pr_baseline_tamper["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == ".grafr/shapes/architecture.shacl.ttl")
    );
}

#[test]
fn behavioral_gate_refuses_untrusted_commands_stores_trust_outside_repo_invalidates_on_config_change_and_reports_failures()
 {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let ws = TestWorkspace::new().expect("create test workspace");
    let external_dir = ws.non_git_dir();
    let trust_store_path = external_dir.join("isolated-trust-ledger.json");
    let trust_store_str = trust_store_path.to_str().expect("utf8 trust path");

    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_TRUST_STORE_PATH", trust_store_str);

    repo.run_grafr(&["init"]).assert_success();

    // Configure explicit Behavioral Gate commands (`typecheck`, `lint`, `test`) in `.grafr/config.toml`.
    let base_cfg = repo.read_file(".grafr/config.toml");
    let configured_cfg = base_cfg.replace(
        "[verification]\ntypecheck = []\nlint = []\ntest = []",
        "[verification]\ntypecheck = [\"printf 'typecheck\\\\n' >> .behavioral-order.log\"]\nlint = [\"printf 'lint\\\\n' >> .behavioral-order.log\"]\ntest = [\"printf 'test\\\\n' >> .behavioral-order.log && test ! -f .fail-tests\"]",
    );
    assert_ne!(
        base_cfg, configured_cfg,
        "expected default [verification] block in config.toml"
    );
    repo.write_file(".grafr/config.toml", configured_cfg);
    repo.git_commit_all("chore: configure behavioral gate commands");

    // 1. Before trusting, `trust status` is untrusted and `verify` / `verify --ci` MUST NOT run any shell commands.
    let initial_status = repo
        .run_grafr(&["trust", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(initial_status["trusted"], false);
    assert_eq!(initial_status["status"], "untrusted");
    assert_eq!(initial_status["commands"].as_array().unwrap().len(), 3);

    let untrusted_verify = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(untrusted_verify["passed"], false);
    assert_eq!(untrusted_verify["behavioral_gate"]["passed"], false);
    assert_eq!(untrusted_verify["behavioral_gate"]["trusted"], false);
    assert_eq!(
        untrusted_verify["behavioral_gate"]["trust_status"],
        "untrusted"
    );
    assert!(
        !repo.path().join(".behavioral-order.log").exists(),
        "Behavioral Gate MUST NOT execute any shell command before human trust is granted"
    );

    // Non-TTY `grafr trust` without `--yes` must fail rather than silently auto-trusting.
    repo.run_grafr(&["trust"]).assert_failure();
    assert!(!trust_store_path.exists());

    // 2. Grant explicit human trust (`grafr trust --yes`): ledger stored outside repo with `0600` permissions.
    let granted = repo
        .run_grafr(&["trust", "--yes", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(granted["trusted"], true);
    assert_eq!(granted["status"], "trusted");
    assert!(
        trust_store_path.is_file(),
        "trust ledger must be created at GRAFR_TRUST_STORE_PATH outside the repository"
    );
    assert!(
        !trust_store_path.starts_with(repo.path()),
        "trust ledger must never reside inside the repository tree"
    );
    #[cfg(unix)]
    {
        let ledger_mode = std::fs::metadata(&trust_store_path)
            .expect("stat trust ledger")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            ledger_mode, 0o600,
            "trust ledger outside repo must use 0600 permissions"
        );
    }

    // 3. Trusted `grafr verify --ci` runs `typecheck` -> `lint` -> `test` in deterministic order and passes.
    let trusted_verify = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(trusted_verify["passed"], true);
    assert_eq!(trusted_verify["behavioral_gate"]["passed"], true);
    assert_eq!(trusted_verify["behavioral_gate"]["trusted"], true);
    assert_eq!(
        trusted_verify["behavioral_gate"]["results"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        repo.read_file(".behavioral-order.log"),
        "typecheck\nlint\ntest\n"
    );

    // 4. Failing Behavioral Gate command exits non-zero with structured failure diagnostics.
    repo.write_file(".fail-tests", "1");
    let failed_behavioral = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(failed_behavioral["passed"], false);
    assert_eq!(failed_behavioral["governance"]["passed"], true);
    assert_eq!(failed_behavioral["semantic_gate"]["passed"], true);
    assert_eq!(failed_behavioral["behavioral_gate"]["passed"], false);
    let cmd_results = failed_behavioral["behavioral_gate"]["results"]
        .as_array()
        .expect("behavioral results");
    assert_eq!(cmd_results[0]["passed"], true);
    assert_eq!(cmd_results[1]["passed"], true);
    assert_eq!(cmd_results[2]["phase"], "test");
    assert_eq!(cmd_results[2]["passed"], false);
    std::fs::remove_file(repo.path().join(".fail-tests")).unwrap();

    // 5. Modifying `[verification]` commands in `.grafr/config.toml` invalidates the config digest
    // and blocks execution until `grafr trust --yes` is re-confirmed!
    let updated_cfg = repo
        .read_file(".grafr/config.toml")
        .replace(".behavioral-order.log", ".modified-command-ran.log");
    repo.write_file(".grafr/config.toml", updated_cfg);
    repo.git(&["add", ".grafr/config.toml"]).assert_success();
    repo.git(&["commit", "-m", "chore: alter verification commands"])
        .assert_success();

    let changed_status = repo
        .run_grafr(&["trust", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(changed_status["trusted"], false);
    assert_eq!(changed_status["status"], "config_changed");

    let blocked_after_edit = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(
        blocked_after_edit["behavioral_gate"]["trust_status"],
        "config_changed"
    );
    assert!(
        !repo.path().join(".modified-command-ran.log").exists(),
        "modified verification commands must NOT run before re-trusting new config digest"
    );

    // Re-trusting new config digest restores Behavioral Gate execution.
    repo.run_grafr(&["trust", "--yes"]).assert_success();
    repo.run_grafr(&["verify", "--ci", "--json"])
        .assert_success();
    assert!(repo.path().join(".modified-command-ran.log").is_file());

    // 6. Revoking trust (`grafr trust revoke`) blocks subsequent command execution;
    // also verify default XDG user-data-dir fallback works outside the repo when GRAFR_TRUST_STORE_PATH is unset.
    let revoked = repo
        .run_grafr(&["trust", "revoke", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(revoked["trusted"], false);
    assert_eq!(revoked["status"], "untrusted");

    std::fs::remove_file(repo.path().join(".modified-command-ran.log")).unwrap();
    repo.run_grafr(&["verify", "--ci", "--json"])
        .assert_failure();
    assert!(!repo.path().join(".modified-command-ran.log").exists());

    // Verify default user-data-dir resolution (via `XDG_DATA_HOME` outside repo, without `GRAFR_TRUST_STORE_PATH`).
    let xdg_data_home = external_dir.join("xdg-data-home");
    let wt_xdg = ws
        .add_worktree("xdg-default-trust")
        .with_env("XDG_DATA_HOME", xdg_data_home.to_str().unwrap());
    let xdg_trust = wt_xdg
        .run_grafr(&["trust", "--yes", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(xdg_trust["trusted"], true);
    assert!(
        xdg_data_home.join("grafr/trust.json").is_file(),
        "default trust ledger must resolve to $XDG_DATA_HOME/grafr/trust.json outside the repository"
    );
}

#[test]
fn multi_file_shapes_in_repo_trust_rejection_human_diagnostics_and_headless_ci_daemon_cleanup() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();

    // Install a shape template into a secondary `.grafr/shapes/boundaries.shacl.ttl` file.
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "no-circular-modules",
        "--file",
        "boundaries.shacl.ttl",
    ])
    .assert_success();
    assert_zero_blank_nodes_in_turtle(
        "shapes/boundaries.shacl.ttl",
        &repo.read_file(".grafr/shapes/boundaries.shacl.ttl"),
    );

    // Reject path traversal in `--file`.
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "no-circular-modules",
        "--file",
        "../escape.ttl",
    ])
    .assert_failure();

    // Reject attempts to point `GRAFR_TRUST_STORE_PATH` inside the repository tree.
    let inside_repo_trust = repo.path().join(".grafr/in-repo-trust.json");
    repo.run_grafr_with_env(
        &["trust", "--yes"],
        &[(
            "GRAFR_TRUST_STORE_PATH",
            inside_repo_trust.to_str().unwrap(),
        )],
    )
    .assert_failure();
    assert!(!inside_repo_trust.exists());

    repo.git_commit_all("chore: commit multi-file shacl shapes");

    // Stop the daemon so `grafr verify --ci` runs from a cold start, then verify `--ci` leaves no background daemon running.
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    repo.write_file(
        "fixtures/cycle.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/x.rs> a gr:Module ; gr:dependsOn <urn:grafr:entity:src/y.rs> .
<urn:grafr:entity:src/y.rs> a gr:Module ; gr:dependsOn <urn:grafr:entity:src/x.rs> .
"#,
    );

    let human_fail = repo.run_grafr(&["verify", "--ci", "--actual-ttl", "fixtures/cycle.ttl"]);
    human_fail.assert_failure();
    assert!(
        human_fail.stdout.contains("Verification FAILED"),
        "expected human summary in stdout, got:\n{}",
        human_fail.stdout
    );
    assert!(
        human_fail
            .stdout
            .contains("Circular module dependency detected"),
        "expected SHACL message in human output, got:\n{}",
        human_fail.stdout
    );

    let post_ci_daemon = repo
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        post_ci_daemon["running"], false,
        "cold `grafr verify --ci` must shut down its ephemeral daemon before exiting"
    );
}

#[test]
fn blake3_governance_baseline_hash_allows_realized_by_catches_tampering_and_ci_rejects_allow_governance_edits()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"hash-baseline\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn existing_fn() {}\n");
    repo.git_commit_all("chore: initial Rust crate");

    // Initialize Grafr and author an active Change Plan WITHOUT committing `.grafr/` to Git.
    repo.run_grafr(&["init"]).assert_success();
    let req_entity = repo
        .run_grafr(&[
            "plan",
            "add",
            "require-entity",
            "--kind",
            "Callable",
            "--repo-path",
            "src/payments.rs",
            "--qualified-name",
            "authorize",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let req_entity_iri = req_entity["operation_iri"]
        .as_str()
        .expect("operation_iri")
        .to_string();

    repo.run_grafr(&[
        "plan",
        "add",
        "forbid-relation",
        "--from",
        "src/lib.rs",
        "--to",
        "src/legacy.rs",
    ])
    .assert_success();

    // Combining `--ci` and `--allow-governance-edits` must be rejected immediately.
    repo.run_grafr(&["verify", "--ci", "--allow-governance-edits"])
        .assert_failure();

    // Compute and pin deterministic `blake3:<64-hex>` baseline hash before reconciliation.
    let hash_out = repo.run_grafr(&["verify", "--print-baseline-hash"]);
    hash_out.assert_success();
    let baseline_hash = hash_out.stdout.trim().to_string();
    assert!(
        baseline_hash.starts_with("blake3:") && baseline_hash.len() == "blake3:".len() + 64,
        "expected blake3:<64-hex>, got '{baseline_hash}'"
    );

    // Realize the required entity and bind `gr:realizedBy` without committing `.grafr/` to Git.
    repo.write_file("src/lib.rs", "pub mod payments;\npub fn existing_fn() {}\n");
    repo.write_file("src/payments.rs", "pub fn authorize() -> bool { true }\n");
    repo.run_grafr(&[
        "plan",
        "bind",
        "--operation",
        &req_entity_iri,
        "--entity",
        "urn:grafr:entity:src/payments.rs#authorize",
    ])
    .assert_success();

    let realized_pass = repo
        .run_grafr(&["verify", "--ci", "--baseline", &baseline_hash, "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(realized_pass["passed"], true);
    assert_eq!(realized_pass["governance"]["passed"], true);
    assert_eq!(
        realized_pass["governance"]["authorized_realized_by_count"],
        1
    );

    // Tampering with a shape file must fail against the pinned `blake3:` baseline with `modified`.
    let orig_shapes = repo.read_file(".grafr/shapes/architecture.shacl.ttl");
    repo.write_file(
        ".grafr/shapes/architecture.shacl.ttl",
        format!("{orig_shapes}\n# tampered\n"),
    );
    let shape_tamper = repo
        .run_grafr(&["verify", "--ci", "--baseline", &baseline_hash, "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(shape_tamper["governance"]["passed"], false);
    assert_eq!(
        shape_tamper["governance"]["violations"][0]["kind"],
        "modified"
    );
    repo.write_file(".grafr/shapes/architecture.shacl.ttl", &orig_shapes);

    // Attaching `gr:realizedBy` to a non-RequireEntity operation in `.grafr/desired.trig` must also fail!
    let orig_desired = repo.read_file(".grafr/desired.trig");
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:forbid-relation:bad> a gr:ForbidRelation ;
                    gr:relationSource <urn:grafr:entity:src/lib.rs> ;
                    gr:relationTarget <urn:grafr:entity:src/legacy.rs> ;
                    gr:realizedBy <urn:grafr:entity:src/payments.rs#authorize> .
            }
        }
        "#,
    ])
    .assert_success();
    let bad_plan_tamper = repo
        .run_grafr(&["verify", "--ci", "--baseline", &baseline_hash, "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(bad_plan_tamper["governance"]["passed"], false);
    assert_eq!(
        bad_plan_tamper["governance"]["violations"][0]["kind"],
        "modified"
    );
    repo.write_file(".grafr/desired.trig", &orig_desired);
}

#[test]
fn concept_missing_curation_state_fails_public_endpoint_invariant_malformed_forbid_relation_fails_and_empty_shapes_reindexes()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"verify-regressions\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn initial_symbol() {}\n");
    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&["shapes", "add-template", "require-endpoint-concept"])
        .assert_success();
    repo.git_commit_all("chore: baseline with require-endpoint-concept");

    // 1. Public endpoint bound via curated SemanticBinding to a skos:Concept MISSING `gr:curationState` must FAIL.
    repo.write_file(
        "fixtures/missing_concept_state.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/api.rs> a gr:Module ;
    gr:defines <urn:grafr:entity:src/api.rs#submit_order> .
<urn:grafr:entity:src/api.rs#submit_order> a gr:Endpoint ;
    gr:visibility "public" .
"#,
    );
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:orders-uncurated> a skos:Concept ;
                    skos:prefLabel "Orders Uncurated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:submit_order> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/api.rs#submit_order> ;
                    gr:boundConcept <urn:grafr:concept:orders-uncurated> ;
                    gr:interfaceFingerprint "blake3:1234" ;
                    gr:curationState "curated" .
            }
        }
        "#,
    ])
    .assert_success();

    let missing_state_fail = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--actual-ttl",
            "fixtures/missing_concept_state.ttl",
            "--json",
        ])
        .assert_failure()
        .stdout_json();
    assert_eq!(missing_state_fail["semantic_gate"]["passed"], false);
    assert!(
        missing_state_fail["semantic_gate"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["focus_node"]
                .as_str()
                .unwrap_or_default()
                .contains("#submit_order")),
        "expected PublicEndpointCuratedConcept violation when concept lacks gr:curationState: {missing_state_fail}"
    );

    // Adding explicit `gr:curationState "curated"` on the concept satisfies the invariant.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:orders-uncurated> gr:curationState "curated" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.run_grafr(&[
        "verify",
        "--ci",
        "--actual-ttl",
        "fixtures/missing_concept_state.ttl",
        "--json",
    ])
    .assert_success();

    // 2. Malformed ForbidRelation missing `gr:relationSource` or `gr:relationTarget` must fail evaluation.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:forbid-relation:malformed> a gr:ForbidRelation ;
                    gr:relationSource <urn:grafr:entity:src/lib.rs> ;
                    gr:intentPrompt "Missing relationTarget must fail" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all("chore: commit malformed forbid-relation baseline");

    let malformed_plan_fail = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(malformed_plan_fail["semantic_gate"]["passed"], false);
    let unsatisfied = malformed_plan_fail["semantic_gate"]["unsatisfied_plan_operations"]
        .as_array()
        .expect("unsatisfied_plan_operations");
    assert_eq!(unsatisfied.len(), 1);
    assert_eq!(
        unsatisfied[0]["operation_iri"],
        "urn:grafr:plan:forbid-relation:malformed"
    );
    assert_eq!(unsatisfied[0]["satisfied"], false);
    assert!(
        unsatisfied[0]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("relationSource or gr:relationTarget"),
        "expected clear missing-endpoint message, got {}",
        unsatisfied[0]
    );

    // 3. Even when `.grafr/shapes/` AND `.grafr/desired.trig` are both empty, `grafr verify` must
    // still trigger incremental re-indexing of modified source files into `graph:actual`.
    repo.run_grafr(&["plan", "complete", "--force"])
        .assert_success();
    repo.write_file(
        ".grafr/shapes/architecture.shacl.ttl",
        "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
    );
    repo.git_commit_all("chore: empty shapes and empty desired plan");

    repo.write_file(
        "src/lib.rs",
        "pub fn initial_symbol() {}\npub fn added_before_empty_verify() {}\n",
    );
    repo.run_grafr(&["verify", "--json"]).assert_success();

    let ask_reindexed = repo
        .run_grafr(&[
            "query",
            "--json",
            "ASK { GRAPH <urn:grafr:graph:actual> { <urn:grafr:entity:src/lib.rs#added_before_empty_verify> ?p ?o } }",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(
        ask_reindexed["boolean"], true,
        "empty-shapes + empty-plan `grafr verify` must still re-index modified source files"
    );
}

#[test]
fn trust_store_rejects_nested_nonexistent_and_dotdot_paths_inside_repo() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    let outside = ws.non_git_dir();

    repo.run_grafr(&["init"]).assert_success();

    let nested_inside = repo.path().join("nonexistent/nested/trust.json");
    repo.run_grafr_with_env(
        &["trust", "--yes"],
        &[("GRAFR_TRUST_STORE_PATH", nested_inside.to_str().unwrap())],
    )
    .assert_failure();
    assert!(!nested_inside.exists());

    let repo_name = repo
        .path()
        .file_name()
        .expect("repo dir name")
        .to_str()
        .expect("utf8 repo name");
    let dotdot_into_repo = outside.join("..").join(repo_name).join("nested/trust.json");
    repo.run_grafr_with_env(
        &["trust", "--yes"],
        &[("GRAFR_TRUST_STORE_PATH", dotdot_into_repo.to_str().unwrap())],
    )
    .assert_failure();
    assert!(!repo.path().join("nested/trust.json").exists());
}

#[test]
fn governance_rejects_invalid_and_duplicate_realized_by_for_git_and_blake3_baselines() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"realized-by-strict\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn impl_one() {}\npub fn impl_two() {}\n");
    repo.run_grafr(&["init"]).assert_success();

    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:require-entity:strict> a gr:RequireEntity ;
                    gr:entityKind "Callable" ;
                    gr:repoPath "src/lib.rs" ;
                    gr:qualifiedName "impl_one" ;
                    gr:intentPrompt "Realize strict entity requirement" .
            }
        }
        "#,
    ])
    .assert_success();

    let orig_desired = repo.read_file(".grafr/desired.trig");
    let hash_out = repo.run_grafr(&["verify", "--print-baseline-hash"]);
    hash_out.assert_success();
    let baseline_hash = hash_out.stdout.trim().to_string();

    repo.git_commit_all("chore: commit baseline with RequireEntity");

    // 1. Non-CodeEntity `gr:realizedBy <https://evil.example/not-entity>` fails both Git and blake3 baselines.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:require-entity:strict> gr:realizedBy <https://evil.example/not-entity> .
            }
        }
        "#,
    ])
    .assert_success();

    let git_evil = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(git_evil["governance"]["passed"], false);
    assert_eq!(
        git_evil["governance"]["violations"][0]["kind"],
        "unauthorized_plan_edit"
    );

    let hash_evil = repo
        .run_grafr(&["verify", "--ci", "--baseline", &baseline_hash, "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(hash_evil["governance"]["passed"], false);

    // 2. Duplicate valid `gr:realizedBy` quads on the same `RequireEntity` fail both Git and blake3 baselines.
    repo.write_file(".grafr/desired.trig", &orig_desired);
    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:require-entity:strict> gr:realizedBy <urn:grafr:entity:src/lib.rs#impl_one> ,
                                                                     <urn:grafr:entity:src/lib.rs#impl_two> .
            }
        }
        "#,
    ])
    .assert_success();

    let git_dup = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(git_dup["governance"]["passed"], false);
    assert_eq!(
        git_dup["governance"]["violations"][0]["kind"],
        "unauthorized_plan_edit"
    );

    let hash_dup = repo
        .run_grafr(&["verify", "--ci", "--baseline", &baseline_hash, "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(hash_dup["governance"]["passed"], false);
    assert_eq!(
        hash_dup["governance"]["violations"][0]["kind"],
        "unauthorized_plan_edit"
    );
}
