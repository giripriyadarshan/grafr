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

#[test]
fn stage1_scope_fence_enforces_allowed_and_frozen_boundaries_and_exempts_semantic_and_draft_staging()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"scope-fence-test\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/bill/invoice.rs", "pub fn invoice() {}\n");
    repo.write_file("src/bill/kernel.rs", "pub fn kernel_rule() {}\n");
    repo.write_file("src/billing/other.rs", "pub fn other() {}\n");
    repo.run_grafr(&["init"]).assert_success();

    let fence = repo
        .run_grafr(&[
            "plan",
            "add-scope-fence",
            "--allow",
            "src/bill",
            "--freeze",
            "src/bill/kernel.rs",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let fence_iri = fence["operation_iri"]
        .as_str()
        .expect("fence operation_iri")
        .to_string();

    repo.git_commit_all("chore: commit baseline with ScopeFence");

    // 1. Editing allowed path + exempt semantic/vocab/plan-draft files passes Stage 1 & full verify.
    repo.write_file(
        "src/bill/invoice.rs",
        "pub fn invoice() {}\npub fn invoice_v2() {}\n",
    );
    repo.write_file(
        ".grafr/semantic/src.trig",
        "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
    );
    repo.write_file(
        ".grafr/vocabulary.ttl",
        "@prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n",
    );
    repo.write_file(
        ".grafr/plan-draft.trig",
        "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
    );

    let ok_report = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(ok_report["passed"], true);
    assert_eq!(ok_report["scope_fence_passed"], true);
    assert_eq!(ok_report["governance"]["passed"], true);

    std::fs::remove_file(repo.path().join(".grafr/plan-draft.trig")).unwrap();

    // 2. Partial-segment sibling `src/billing/other.rs` must NOT match `src/bill` and fails Stage 1.
    repo.write_file(
        "src/billing/other.rs",
        "pub fn other() {}\npub fn leaked() {}\n",
    );
    let out_of_scope = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(out_of_scope["passed"], false);
    assert_eq!(out_of_scope["scope_fence_passed"], false);
    assert_eq!(out_of_scope["governance"]["passed"], false);
    assert_eq!(out_of_scope["semantic_gate"]["skipped"], true);
    let oos_violations = out_of_scope["governance"]["violations"]
        .as_array()
        .expect("violations");
    assert!(oos_violations.iter().any(|v| {
        v["path"] == "src/billing/other.rs"
            && v["kind"] == "out_of_scope_edit"
            && v["message"]
                .as_str()
                .unwrap_or_default()
                .contains(&fence_iri)
    }));

    repo.git(&["checkout", "HEAD", "--", "src/billing/other.rs"])
        .assert_success();

    // 3. Frozen path inside allowed prefix (`src/bill/kernel.rs` inside `src/bill`) MUST fail closed.
    repo.write_file(
        "src/bill/kernel.rs",
        "pub fn kernel_rule() { /* tampered */ }\n",
    );
    let frozen_fail = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_failure()
        .stdout_json();
    assert_eq!(frozen_fail["passed"], false);
    assert_eq!(frozen_fail["scope_fence_passed"], false);
    let frozen_violations = frozen_fail["governance"]["violations"]
        .as_array()
        .expect("violations");
    assert!(frozen_violations.iter().any(|v| {
        v["path"] == "src/bill/kernel.rs"
            && v["kind"] == "frozen_path_modified"
            && v["message"]
                .as_str()
                .unwrap_or_default()
                .contains(&fence_iri)
    }));

    // Explicit human `--allow-governance-edits` override permits it.
    let override_ok = repo
        .run_grafr(&["verify", "--allow-governance-edits", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(override_ok["passed"], true);
    assert_eq!(override_ok["scope_fence_passed"], true);
}

#[test]
fn closed_loop_plan_ops_contracts_forbid_entity_freeze_interface_require_test_and_undocumented_additions()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let external_dir = ws.non_git_dir();
    let trust_store_path = external_dir.join("closed-loop-trust.json");
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_TRUST_STORE_PATH", trust_store_path.to_str().unwrap());

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"closed-loop-plan\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\npub mod legacy;\n");
    repo.write_file("src/api.rs", "pub fn stable_api(x: i32) -> i32 { x + 1 }\n");
    repo.write_file("src/legacy.rs", "pub fn old_helper() {}\n");
    repo.write_file(
        "tests/api_test.rs",
        "use closed_loop_plan::api::stable_api;\n#[test]\nfn test_stable_api() { assert_eq!(stable_api(1), 2); }\n",
    );
    repo.run_grafr(&["init"]).assert_success();

    // Configure an explicitly trusted test command in `.grafr/config.toml` and trust it.
    let base_cfg = repo.read_file(".grafr/config.toml");
    let cfg_with_test =
        base_cfg.replace("test = []", "test = [\"printf 'ok' > .trusted-test-ran\"]");
    repo.write_file(".grafr/config.toml", cfg_with_test);
    repo.run_grafr(&["trust", "--yes"]).assert_success();

    // 1. FreezeInterface auto-populates `expectedFingerprint` from `graph:actual`.
    let freeze_added = repo
        .run_grafr(&[
            "plan",
            "add-freeze-interface",
            "--target",
            "src/api.rs#stable_api",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(freeze_added["kind"], "freeze_interface");

    // 2. ForbidEntity asserts `src/legacy.rs` is removed.
    repo.run_grafr(&[
        "plan",
        "add-forbid-entity",
        "--target",
        "src/legacy.rs",
        "--json",
    ])
    .assert_success();

    // 3. RequireContract asserts a concrete contract key.
    repo.run_grafr(&[
        "plan",
        "add-require-contract",
        "--key",
        "http:POST:/api/v1/refunds",
        "--polarity",
        "provider",
        "--json",
    ])
    .assert_success();

    // 4. IntentSpec + linked RequireTest (via `gr:verifies` + trusted `gr:requiredTestCommand`).
    let intent_added = repo
        .run_grafr(&[
            "plan",
            "add",
            "intent-spec",
            "--target",
            "src/api.rs#stable_api",
            "--prompt",
            "Ensure stable_api stays verified by tests",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let intent_iri = intent_added["operation_iri"]
        .as_str()
        .expect("intent iri")
        .to_string();

    repo.run_grafr(&[
        "plan",
        "add-require-test",
        "--target",
        "src/api.rs#stable_api",
        "--command",
        "printf 'ok' > .trusted-test-ran",
        "--linked-intent",
        &intent_iri,
        "--json",
    ])
    .assert_success();

    repo.git_commit_all("chore: commit closed-loop change plan baseline");

    // Initially `ForbidEntity` (`src/legacy.rs` still exists) and `RequireContract` fail.
    let initial_status = repo
        .run_grafr(&["plan", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(initial_status["all_satisfied"], false);
    let ops = initial_status["operations"].as_array().unwrap();
    let intent_op = ops
        .iter()
        .find(|o| o["operation_iri"] == intent_iri)
        .expect("intent op");
    assert_eq!(
        intent_op["intent_verification_quality"],
        "verified_with_test"
    );

    // Remove `src/legacy.rs` and supply `http:POST:/api/v1/refunds` endpoint via fixtures/contracts.ttl.
    repo.write_file("src/lib.rs", "pub mod api;\n");
    std::fs::remove_file(repo.path().join("src/legacy.rs")).unwrap();
    repo.write_file(
        "fixtures/contracts.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/refunds.rs#handle_refund> a gr:Endpoint ;
    gr:contractKey "http:POST:/api/v1/refunds" ;
    gr:visibility "public" .
"#,
    );

    let pass_report = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--actual-ttl",
            "fixtures/contracts.ttl",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(pass_report["passed"], true);
    assert_eq!(
        pass_report["test_evidence_summary"]["verified_with_test"],
        1
    );
    assert_eq!(
        pass_report["test_evidence_summary"]["require_test_total"],
        1
    );
    assert_eq!(
        pass_report["test_evidence_summary"]["require_test_satisfied"],
        1
    );
    assert!(repo.path().join(".trusted-test-ran").is_file());

    // Changing `stable_api` signature breaks `FreezeInterface`!
    repo.write_file(
        "src/api.rs",
        "pub fn stable_api(x: i64, extra: bool) -> i64 { if extra { x } else { 0 } }\n",
    );
    let freeze_fail = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--actual-ttl",
            "fixtures/contracts.ttl",
            "--json",
        ])
        .assert_failure()
        .stdout_json();
    assert_eq!(freeze_fail["semantic_gate"]["passed"], false);
    assert!(
        freeze_fail["semantic_gate"]["unsatisfied_plan_operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["kind"] == "freeze_interface")
    );
    repo.git(&["checkout", "HEAD", "--", "src/api.rs"])
        .assert_success();

    // Zero Undocumented Additions (`--require-bindings`): adding a new public function without
    // a documented `gr:SemanticBinding` (`rdfs:comment`) fails Stage 2; documenting it passes!
    repo.write_file(
        "src/api.rs",
        "pub fn stable_api(x: i32) -> i32 { x + 1 }\npub fn undocumented_fn() {}\n",
    );
    let undoc_fail = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--require-bindings",
            "--actual-ttl",
            "fixtures/contracts.ttl",
            "--json",
        ])
        .assert_failure()
        .stdout_json();
    assert_eq!(undoc_fail["semantic_gate"]["passed"], false);
    assert!(
        undoc_fail["semantic_gate"]["unsatisfied_plan_operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["message"]
                .as_str()
                .unwrap_or_default()
                .contains("undocumented_fn"))
    );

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
                <urn:grafr:concept:api> a skos:Concept ; skos:prefLabel "API" ; gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:undoc> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/api.rs#undocumented_fn> ;
                    gr:boundConcept <urn:grafr:concept:api> ;
                    gr:curationState "curated" ;
                    rdfs:comment "Public API helper for integration tests" .
            }
        }
        "#,
    ])
    .assert_success();

    repo.run_grafr(&[
        "verify",
        "--ci",
        "--require-bindings",
        "--actual-ttl",
        "fixtures/contracts.ttl",
        "--json",
    ])
    .assert_success();

    // Untrusted `gr:requiredTestCommand` not present in `[verification]` MUST fail Stage 3 closed!
    repo.run_grafr(&[
        "plan",
        "add-require-test",
        "--command",
        "echo rogue-command > .rogue-ran",
    ])
    .assert_success();
    repo.git_commit_all("chore: add untrusted requiredTestCommand");

    let rogue_fail = repo
        .run_grafr(&[
            "verify",
            "--ci",
            "--actual-ttl",
            "fixtures/contracts.ttl",
            "--json",
        ])
        .assert_failure()
        .stdout_json();
    assert_eq!(rogue_fail["behavioral_gate"]["passed"], false);
    assert_eq!(
        rogue_fail["behavioral_gate"]["trust_status"],
        "untrusted_plan_command"
    );
    assert!(!repo.path().join(".rogue-ran").exists());
}

#[test]
fn pre_flight_plan_simulation_catches_shacl_violations_before_code_edits_with_zero_disk_mutation() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"sim-test\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod domain;\npub mod infra;\n");
    repo.write_file("src/domain/mod.rs", "pub fn domain_ok() {}\n");
    repo.write_file("src/infra/mod.rs", "pub fn save_row() {}\n");
    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "forbid-dependency",
        "--from",
        "src/domain",
        "--to",
        "src/infra",
    ])
    .assert_success();
    repo.git_commit_all("chore: baseline with domain->infra SHACL invariant");

    // Plan a brand-new domain callable calling infra BEFORE writing any code.
    let req_dom = repo
        .run_grafr(&[
            "plan",
            "add",
            "require-entity",
            "--kind",
            "Callable",
            "--repo-path",
            "src/domain/service.rs",
            "--qualified-name",
            "process_order",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let req_dom_iri = req_dom["operation_iri"].as_str().unwrap().to_string();

    repo.run_grafr(&[
        "plan",
        "add",
        "require-relation",
        "--from",
        &req_dom_iri,
        "--to",
        "src/infra/mod.rs#save_row",
        "--kind",
        "calls",
    ])
    .assert_success();

    let desired_before = repo.read_file(".grafr/desired.trig");
    let sim = repo
        .run_grafr(&["plan", "simulate", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(sim["predicted_passed"], false);
    assert_eq!(sim["risk_level"], "high");
    assert_eq!(sim["preexisting_violation_count"], 0);
    let new_violations = sim["new_violations"].as_array().expect("new_violations");
    assert!(
        new_violations.iter().any(|v| v["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Forbidden dependency")),
        "expected SHACL ForbidDependency violation in simulation, got {new_violations:?}"
    );
    assert!(!repo.path().join("src/domain/service.rs").exists());
    assert_eq!(repo.read_file(".grafr/desired.trig"), desired_before);
}

#[test]
fn plan_draft_lifecycle_enforces_human_only_approval_and_replace_active_guard() {
    use grafr_verify::plan::{
        PlanActor, RequireEntitySpec, approve_plan_draft, build_require_entity_triples,
        discard_plan_draft, write_plan_draft,
    };

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    repo.run_grafr(&["init"]).assert_success();

    let agent_iri = oxrdf::NamedNode::new("urn:grafr:agent:mcp:coder").unwrap();

    // 1. Empty draft is rejected even for PlanDraft.
    let empty_err = write_plan_draft(repo.path(), PlanActor::ExternalAgent, &[], Some(&agent_iri))
        .expect_err("empty draft must be rejected");
    assert!(empty_err.to_string().contains("empty"));

    // 2. Non-empty draft proposed by ExternalAgent succeeds and writes `.grafr/plan-draft.trig`.
    let (_, draft_triples) = build_require_entity_triples(&RequireEntitySpec {
        entity_kind: Some("Callable".to_string()),
        repo_path: Some("src/billing.rs".to_string()),
        qualified_name: Some("issue_refund".to_string()),
        intent_prompt: Some("Add refund handler".to_string()),
        ..Default::default()
    })
    .expect("build draft triples");

    let quad_count = write_plan_draft(
        repo.path(),
        PlanActor::ExternalAgent,
        &draft_triples,
        Some(&agent_iri),
    )
    .expect("write draft");
    assert!(quad_count > 0);
    let draft_raw = repo.read_file(".grafr/plan-draft.trig");
    assert!(!draft_raw.contains("_:") && !draft_raw.contains('['));
    assert!(draft_raw.contains("urn:grafr:agent:mcp:coder"));

    // 3. ExternalAgent CANNOT discard or approve drafts.
    discard_plan_draft(repo.path(), PlanActor::ExternalAgent)
        .expect_err("ExternalAgent must not discard draft");

    let store = grafr_core::store::GrafrStore::open_worktree(repo.path()).ok();
    drop(store);
    // Stop daemon briefly or test CLI + kernel guard via CLI `plan draft show` and `plan approve`.
    let draft_show = repo
        .run_grafr(&["plan", "draft", "show", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(draft_show["has_draft"], true);
    assert_eq!(draft_show["agent_id"], "urn:grafr:agent:mcp:coder");
    assert_eq!(draft_show["plan"]["total_operations"], 1);

    let draft_sim = repo
        .run_grafr(&["plan", "simulate", "--draft", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(draft_sim["predicted_passed"], true);

    // 4. Add an active operation in `.grafr/desired.trig`; `plan approve` without `--replace-active` refuses.
    repo.run_grafr(&[
        "plan",
        "add",
        "forbid-relation",
        "--from",
        "src/a.rs",
        "--to",
        "src/b.rs",
    ])
    .assert_success();
    repo.run_grafr(&["plan", "approve"]).assert_failure();
    assert!(repo.path().join(".grafr/plan-draft.trig").is_file());

    // 5. `grafr plan approve --replace-active` promotes draft and clears `.grafr/plan-draft.trig`.
    let approved = repo
        .run_grafr(&["plan", "approve", "--replace-active", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(approved["active"], true);
    assert_eq!(approved["total_operations"], 1);
    assert!(!repo.path().join(".grafr/plan-draft.trig").exists());

    // 6. Test `plan draft discard` removes a subsequent draft cleanly.
    write_plan_draft(
        repo.path(),
        PlanActor::ExternalAgent,
        &draft_triples,
        Some(&agent_iri),
    )
    .expect("write second draft");
    let discarded = repo
        .run_grafr(&["plan", "draft", "discard", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(discarded["discarded"], true);
    assert!(!repo.path().join(".grafr/plan-draft.trig").exists());

    // Ensure `approve_plan_draft` directly rejects `ExternalAgent`.
    write_plan_draft(
        repo.path(),
        PlanActor::ExternalAgent,
        &draft_triples,
        Some(&agent_iri),
    )
    .expect("write third draft");
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    let client = grafr_core::daemon::client::DaemonClient::for_worktree(repo.path());
    let exe = std::env::current_exe().unwrap();
    let backend = grafr_verify::plan::PlanBackend::Daemon {
        client: &client,
        daemon_exe: &exe,
    };
    let err = approve_plan_draft(repo.path(), &backend, PlanActor::ExternalAgent, true)
        .expect_err("ExternalAgent must not approve draft");
    assert!(err.to_string().contains("human"));
}

#[test]
fn verification_modes_fast_affected_and_full_enforce_scoped_trust_and_ci_fast_rejection() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let external_dir = ws.non_git_dir();
    let trust_store_path = external_dir.join("modes-trust.json");
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_TRUST_STORE_PATH", trust_store_path.to_str().unwrap());

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"modes-test\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod billing;\npub mod orders;\n");
    repo.write_file("src/billing/mod.rs", "pub fn bill() -> i32 { 1 }\n");
    repo.write_file("src/orders/mod.rs", "pub fn order() -> i32 { 2 }\n");
    repo.run_grafr(&["init"]).assert_success();

    let cfg = repo.read_file(".grafr/config.toml");
    let updated_cfg = format!(
        "{}\n[verification.scoped]\n\"src/billing\" = [\"printf 'billing\\n' >> .mode.log\"]\n",
        cfg.replace("test = []", "test = [\"printf 'full\\n' >> .mode.log\"]",)
    );
    repo.write_file(".grafr/config.toml", updated_cfg);
    repo.git_commit_all("chore: configure full and scoped verification");
    repo.run_grafr(&["trust", "--yes"]).assert_success();

    // 1. `--ci --mode fast` is rejected fail-closed.
    repo.run_grafr(&["verify", "--ci", "--mode", "fast"])
        .assert_failure();

    // 2. `--mode fast` skips Stage 3 Behavioral Gate without executing commands.
    let fast_res = repo
        .run_grafr(&["verify", "--mode", "fast", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(fast_res["mode"], "fast");
    assert_eq!(fast_res["behavioral_gate"]["skipped"], true);
    assert_eq!(
        fast_res["behavioral_gate"]["trust_status"],
        "skipped_fast_mode"
    );
    assert!(!repo.path().join(".mode.log").exists());

    // 3. Editing `src/billing/mod.rs` with `--mode affected` runs ONLY `scoped["src/billing"]`.
    repo.write_file("src/billing/mod.rs", "pub fn bill() -> i32 { 42 }\n");
    let affected_res = repo
        .run_grafr(&["verify", "--ci", "--mode", "affected", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(affected_res["mode"], "affected");
    assert_eq!(affected_res["behavioral_gate"]["passed"], true);
    assert_eq!(repo.read_file(".mode.log"), "billing\n");

    // 4. Reverting `src/billing/mod.rs` and editing `src/orders/mod.rs` (no scoped match)
    // falls back to full `[verification]` suite!
    std::fs::remove_file(repo.path().join(".mode.log")).unwrap();
    repo.git(&["checkout", "HEAD", "--", "src/billing/mod.rs"])
        .assert_success();
    repo.write_file("src/orders/mod.rs", "pub fn order() -> i32 { 99 }\n");
    let fallback_res = repo
        .run_grafr(&["verify", "--ci", "--mode", "affected", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(fallback_res["mode"], "affected");
    assert_eq!(fallback_res["behavioral_gate"]["passed"], true);
    assert_eq!(repo.read_file(".mode.log"), "full\n");
}

#[test]
fn verify_pr_report_and_receipt_emit_deterministic_outputs_on_passing_and_failing_repos() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let external_dir = ws.non_git_dir();
    let trust_store_path = external_dir.join("receipt-trust.json");
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_TRUST_STORE_PATH", trust_store_path.to_str().unwrap());

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"pr-receipt-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/lib.rs",
        "pub mod domain;\npub mod infra;\npub mod api;\n",
    );
    repo.write_file("src/domain/mod.rs", "pub fn validate() -> bool { true }\n");
    repo.write_file("src/infra/mod.rs", "pub fn store_row() -> bool { true }\n");
    repo.write_file(
        "src/api/mod.rs",
        "pub fn handle_ok() -> bool { crate::domain::validate() }\n",
    );

    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "forbid-dependency",
        "--from",
        "src/domain",
        "--to",
        "src/infra",
    ])
    .assert_success();

    let cfg = repo.read_file(".grafr/config.toml");
    let verified_log_path = external_dir.join("verified.log");
    let test_cmd = format!("printf 'ok' > '{}'", verified_log_path.display());
    repo.write_file(
        ".grafr/config.toml",
        cfg.replace("test = []", &format!("test = [{test_cmd:?}]")),
    );

    repo.run_grafr(&[
        "plan",
        "add-scope-fence",
        "--allow",
        "src/api",
        "--allow",
        "src/domain",
    ])
    .assert_success();
    repo.git_commit_all("chore: baseline with architecture shapes and scope fence");
    repo.run_grafr(&["trust", "--yes"]).assert_success();

    // 1. Passing run emits PR report + deterministic JSON receipt.
    let pr_pass_path = external_dir.join("pr-pass.md");
    let receipt_pass_path = external_dir.join("receipt-pass.json");
    repo.run_grafr(&[
        "verify",
        "--ci",
        "--pr-report",
        pr_pass_path.to_str().unwrap(),
        "--receipt",
        receipt_pass_path.to_str().unwrap(),
    ])
    .assert_success();

    let pr_pass = std::fs::read_to_string(&pr_pass_path).expect("read pr-pass.md");
    assert!(pr_pass.contains("## Grafr Architectural Verification Report"));
    assert!(pr_pass.contains("**PASSED**"));
    assert!(pr_pass.contains("% Resolved"));
    assert!(pr_pass.contains(&format!("| test | `{test_cmd}` | PASS | 0 |")));

    let receipt_pass: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_pass_path).unwrap())
            .expect("parse receipt-pass.json");
    assert_eq!(receipt_pass["schema_version"], "1");
    assert_eq!(receipt_pass["overall_passed"], true);
    assert_eq!(receipt_pass["mode"], "full");
    assert_eq!(receipt_pass["worktree_clean"], true);
    assert_ne!(receipt_pass["commit_sha"], "HEAD");
    assert_eq!(receipt_pass["scope_fence_summary"]["passed"], true);
    assert_eq!(receipt_pass["shacl_summary"]["passed"], true);
    assert_eq!(receipt_pass["shacl_summary"]["violation_count"], 0);
    let hashes = receipt_pass["governance_artifact_hashes"]
        .as_object()
        .expect("governance_artifact_hashes");
    assert!(
        hashes[".grafr/config.toml"]
            .as_str()
            .unwrap()
            .starts_with("blake3:")
    );
    assert!(
        hashes[".grafr/ontology.ttl"]
            .as_str()
            .unwrap()
            .starts_with("blake3:")
    );
    assert!(
        hashes[".grafr/shapes/architecture.shacl.ttl"]
            .as_str()
            .unwrap()
            .starts_with("blake3:")
    );
    assert!(
        hashes[".grafr/desired.trig"]
            .as_str()
            .unwrap()
            .starts_with("blake3:")
    );

    // 2. Also verify `--pr-report -` writes pure Markdown to stdout.
    let stdout_pr_res = repo.run_grafr(&["verify", "--ci", "--pr-report", "-"]);
    let stdout_pr = stdout_pr_res.assert_success();
    assert!(
        stdout_pr
            .stdout
            .contains("## Grafr Architectural Verification Report")
    );
    assert!(stdout_pr.stdout.contains("**PASSED**"));

    // 3. Failing run (ScopeFence violation + SHACL violation) STILL writes BOTH files before non-zero exit!
    repo.write_file(
        "src/domain/mod.rs",
        "pub fn validate() -> bool { crate::infra::store_row() }\n",
    );
    repo.write_file("src/infra/mod.rs", "pub fn store_row() -> bool { false }\n");

    let pr_fail_path = external_dir.join("pr-fail.md");
    let receipt_fail_path = external_dir.join("receipt-fail.json");
    repo.run_grafr(&[
        "verify",
        "--ci",
        "--pr-report",
        pr_fail_path.to_str().unwrap(),
        "--receipt",
        receipt_fail_path.to_str().unwrap(),
    ])
    .assert_failure();

    let pr_fail = std::fs::read_to_string(&pr_fail_path).expect("read pr-fail.md");
    assert!(pr_fail.contains("**BLOCKED**"));
    assert!(pr_fail.contains("Scope Fence"));
    assert!(pr_fail.contains("src/infra/mod.rs"));

    let receipt_fail: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_fail_path).unwrap())
            .expect("parse receipt-fail.json");
    assert_eq!(receipt_fail["schema_version"], "1");
    assert_eq!(receipt_fail["overall_passed"], false);
    assert_eq!(receipt_fail["scope_fence_summary"]["passed"], false);
    assert!(
        !receipt_fail["scope_fence_summary"]["violations"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn plan_status_complete_and_draft_respect_semantic_bindings_in_semantic_trig_when_require_semantic_binding_is_true()
 {
    use grafr_verify::plan::{
        PlanActor, RequireEntitySpec, build_require_entity_triples, write_plan_draft,
    };

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"plan-semantic-binding\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn existing_entry() {}\n");
    repo.run_grafr(&["init"]).assert_success();

    let added = repo
        .run_grafr(&[
            "plan",
            "add",
            "require-entity",
            "--kind",
            "Callable",
            "--repo-path",
            "src/billing.rs",
            "--qualified-name",
            "charge",
            "--require-bindings",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let op_iri = added["operation_iri"]
        .as_str()
        .expect("operation_iri")
        .to_string();
    assert!(
        repo.read_file(".grafr/desired.trig")
            .contains("requireSemanticBinding"),
        "expected gr:requireSemanticBinding true in .grafr/desired.trig"
    );

    repo.git_commit_all("chore: commit baseline with requireSemanticBinding plan");

    // Realize `src/billing.rs#charge` in source code WITHOUT a SemanticBinding first.
    repo.write_file(
        "src/lib.rs",
        "pub mod billing;\npub fn existing_entry() {}\n",
    );
    repo.write_file(
        "src/billing.rs",
        "pub fn charge(cents: u64) -> bool { cents > 0 }\n",
    );

    let status_undoc = repo
        .run_grafr(&["plan", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(status_undoc["all_satisfied"], false);
    assert_eq!(status_undoc["unsatisfied_count"], 1);
    assert_eq!(status_undoc["operations"][0]["operation_iri"], op_iri);
    assert_eq!(
        status_undoc["operations"][0]["require_semantic_binding"],
        true
    );

    // Without a documented SemanticBinding, `plan complete` (without --force) and `verify --ci` must fail.
    repo.run_grafr(&["plan", "complete"]).assert_failure();
    repo.run_grafr(&["verify", "--ci", "--json"])
        .assert_failure();

    // Write a documented `gr:SemanticBinding` (with non-empty `rdfs:comment`) directly to `.grafr/semantic/src.trig`.
    repo.write_file(
        ".grafr/vocabulary.ttl",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .

<urn:grafr:concept:billing> a skos:Concept ;
    skos:prefLabel "Billing" ;
    gr:curationState "curated" .
"#,
    );
    repo.write_file(
        ".grafr/semantic/src.trig",
        r#"@prefix gr: <https://grafr.dev/ontology/core#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

GRAPH <urn:grafr:graph:semantic> {
    <urn:grafr:binding:billing_charge> a gr:SemanticBinding ;
        gr:subjectEntity <urn:grafr:entity:src/billing.rs#charge> ;
        gr:boundConcept <urn:grafr:concept:billing> ;
        gr:curationState "curated" ;
        rdfs:comment "Authorizes and validates positive billing charge amounts." .
}
"#,
    );

    // 1. `grafr verify --ci` passes.
    let verify_ok = repo
        .run_grafr(&["verify", "--ci", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(verify_ok["passed"], true);

    // 2. `grafr plan status` fetches `graph:semantic` and reports `all_satisfied: true`.
    let status_ok = repo
        .run_grafr(&["plan", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(status_ok["active"], true);
    assert_eq!(status_ok["all_satisfied"], true);
    assert_eq!(status_ok["satisfied_count"], 1);
    assert_eq!(status_ok["unsatisfied_count"], 0);
    assert_eq!(status_ok["operations"][0]["operation_iri"], op_iri);
    assert_eq!(status_ok["operations"][0]["satisfied"], true);
    assert_eq!(status_ok["operations"][0]["require_semantic_binding"], true);

    // 3. `grafr plan complete` (WITHOUT `--force`) succeeds cleanly and clears `.grafr/desired.trig`.
    let completed = repo
        .run_grafr(&["plan", "complete", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(completed["cleared_operations"], 1);
    assert_eq!(completed["forced"], false);

    let post_complete_status = repo
        .run_grafr(&["plan", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(post_complete_status["active"], false);
    assert_eq!(post_complete_status["total_operations"], 0);

    // 4. `grafr plan draft show` and `grafr plan approve` also respect `graph:semantic` bindings.
    let agent_iri = oxrdf::NamedNode::new("urn:grafr:agent:mcp:coder").unwrap();
    let (_, draft_triples) = build_require_entity_triples(&RequireEntitySpec {
        entity_kind: Some("Callable".to_string()),
        repo_path: Some("src/billing.rs".to_string()),
        qualified_name: Some("charge".to_string()),
        require_semantic_binding: Some(true),
        ..Default::default()
    })
    .expect("build draft triples");
    write_plan_draft(
        repo.path(),
        PlanActor::ExternalAgent,
        &draft_triples,
        Some(&agent_iri),
    )
    .expect("write draft");

    let draft_show = repo
        .run_grafr(&["plan", "draft", "show", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(draft_show["has_draft"], true);
    assert_eq!(draft_show["plan"]["all_satisfied"], true);

    let approved = repo
        .run_grafr(&["plan", "approve", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(approved["all_satisfied"], true);
}

#[test]
fn verify_pr_report_includes_arch_diff_while_daemon_is_running() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"pr-diff-live\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn existing_fn() -> u32 { 1 }\n");
    repo.git_commit_all("initial commit");

    repo.run_grafr(&["init"]).assert_success();
    repo.git_commit_all("init grafr");

    // Start the background daemon so it holds `.grafr/db/LOCK`.
    repo.run_grafr(&["serve", "--no-open", "--json"])
        .assert_success();

    // Add a new public function without committing so `HEAD` diff is non-empty.
    repo.write_file(
        "src/lib.rs",
        "pub fn existing_fn() -> u32 { 1 }\npub fn added_while_daemon_live() -> u32 { 2 }\n",
    );

    let report_path = repo.path().join("pr-review.md");
    repo.run_grafr(&[
        "verify",
        "--mode",
        "fast",
        "--pr-report",
        report_path.to_str().unwrap(),
    ])
    .assert_success();

    let md = std::fs::read_to_string(&report_path).expect("read pr-review.md");
    assert!(
        md.contains("added_while_daemon_live"),
        "expected PR report to include architectural diff while daemon is live:\n{md}"
    );
    assert!(
        md.contains("src/lib.rs"),
        "expected PR report to list touched module src/lib.rs:\n{md}"
    );
}
