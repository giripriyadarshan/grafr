use grafr_test_support::TestWorkspace;
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term, Triple};
use oxttl::{TriGParser, TurtleParser};

fn parse_zero_blank_turtle(label: &str, raw: &str) -> Vec<Triple> {
    assert!(
        !raw.contains("<<<<<<<") && !raw.contains("=======") && !raw.contains(">>>>>>>"),
        "{label} must not contain raw Git conflict markers:\n{raw}"
    );
    assert!(
        !raw.contains("_:"),
        "{label} must not contain anonymous blank node identifiers:\n{raw}"
    );
    let mut triples = Vec::new();
    for item in TurtleParser::new().for_slice(raw.as_bytes()) {
        let triple = item.unwrap_or_else(|err| panic!("{label} failed Turtle parse: {err}\n{raw}"));
        assert!(
            !matches!(triple.subject, NamedOrBlankNode::BlankNode(_))
                && !matches!(triple.object, Term::BlankNode(_)),
            "{label} contained an anonymous blank node: {triple:?}"
        );
        triples.push(triple);
    }
    triples
}

fn parse_zero_blank_trig(label: &str, raw: &str) -> Vec<Quad> {
    assert!(
        !raw.contains("<<<<<<<") && !raw.contains("=======") && !raw.contains(">>>>>>>"),
        "{label} must not contain raw Git conflict markers:\n{raw}"
    );
    assert!(
        !raw.contains("_:"),
        "{label} must not contain anonymous blank node identifiers:\n{raw}"
    );
    let mut quads = Vec::new();
    for item in TriGParser::new().for_slice(raw.as_bytes()) {
        let quad = item.unwrap_or_else(|err| panic!("{label} failed TriG parse: {err}\n{raw}"));
        assert!(
            !matches!(quad.subject, NamedOrBlankNode::BlankNode(_))
                && !matches!(quad.object, Term::BlankNode(_))
                && !matches!(quad.graph_name, GraphName::BlankNode(_)),
            "{label} contained an anonymous blank node: {quad:?}"
        );
        quads.push(quad);
    }
    quads
}

#[test]
fn init_configures_gitattributes_and_local_git_merge_driver_idempotently() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    // Pre-existing user `.gitattributes` rule must be preserved rather than overwritten.
    repo.write_file(".gitattributes", "* text=auto eol=lf\n");

    repo.run_grafr(&["init"]).assert_success();

    let gitattributes_first = repo.read_file(".gitattributes");
    assert!(
        gitattributes_first.contains("* text=auto eol=lf"),
        "grafr init must preserve existing .gitattributes rules:\n{gitattributes_first}"
    );
    assert!(
        gitattributes_first.contains(".grafr/*.ttl merge=grafr-rdf"),
        "grafr init must configure .grafr/*.ttl merge=grafr-rdf:\n{gitattributes_first}"
    );
    assert!(
        gitattributes_first.contains(".grafr/**/*.trig merge=grafr-rdf"),
        "grafr init must configure .grafr/**/*.trig merge=grafr-rdf:\n{gitattributes_first}"
    );

    // Git itself must resolve `merge: grafr-rdf` across all tracked Turtle and TriG paths.
    for tracked_rdf_path in [
        ".grafr/ontology.ttl",
        ".grafr/vocabulary.ttl",
        ".grafr/shapes/architecture.shacl.ttl",
        ".grafr/desired.trig",
        ".grafr/semantic/billing.trig",
    ] {
        let attr = repo
            .git(&["check-attr", "merge", tracked_rdf_path])
            .assert_success()
            .stdout
            .clone();
        assert!(
            attr.trim().ends_with("merge: grafr-rdf"),
            "expected git check-attr merge on {tracked_rdf_path} to resolve to grafr-rdf, got: {attr}"
        );
    }

    // Local `.git/config` must register `merge.grafr-rdf.driver` pointing to `merge-driver %O %A %B`.
    let driver_cmd = repo
        .git(&["config", "--local", "--get", "merge.grafr-rdf.driver"])
        .assert_success()
        .stdout
        .trim()
        .to_string();
    assert!(
        driver_cmd.contains("merge-driver %O %A %B"),
        "expected merge.grafr-rdf.driver to invoke `merge-driver %O %A %B`, got: {driver_cmd}"
    );

    let driver_name = repo
        .git(&["config", "--local", "--get", "merge.grafr-rdf.name"])
        .assert_success()
        .stdout
        .trim()
        .to_string();
    assert!(
        !driver_name.is_empty(),
        "expected human-readable merge.grafr-rdf.name in local .git/config"
    );

    // Re-running `grafr init` must be strictly idempotent (zero duplicate lines in `.gitattributes`).
    repo.run_grafr(&["init"]).assert_success();
    let gitattributes_second = repo.read_file(".gitattributes");
    assert_eq!(
        gitattributes_first, gitattributes_second,
        "re-running `grafr init` must not duplicate .gitattributes entries"
    );
}

#[test]
fn git_merge_cleanly_combines_concurrent_domain_concept_additions_promotions_and_deletions_in_vocabulary_ttl()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:legacy> a skos:Concept ;
                    skos:prefLabel "Legacy Monolith" ;
                    gr:curationState "inferred" .
                <urn:grafr:concept:orders> a skos:Concept ;
                    skos:prefLabel "Order Management" ;
                    gr:curationState "curated" .
                <urn:grafr:concept:payments> a skos:Concept ;
                    skos:prefLabel "Payments" ;
                    gr:curationState "inferred" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all("chore: seed base domain concepts");

    // Branch A (`feat/team-alpha`): promote `payments` from `inferred` -> `curated`, add altLabel,
    // and add adjacent concept `payment-gateway`.
    repo.git(&["checkout", "-b", "feat/team-alpha"])
        .assert_success();
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        DELETE DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> gr:curationState "inferred" .
            }
        };
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> gr:curationState "curated" ;
                    skos:altLabel "Billing" .
                <urn:grafr:concept:payment-gateway> a skos:Concept ;
                    skos:prefLabel "Payment Gateway" ;
                    skos:broader <urn:grafr:concept:payments> ;
                    gr:curationState "inferred" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all("feat(alpha): curate payments and add payment-gateway concept");

    // Branch B (`feat/team-beta` from `main`): remove `legacy`, enrich `payments` with a distinct
    // altLabel + French prefLabel, and add adjacent concept `payouts`.
    repo.git(&["checkout", "main"]).assert_success();
    repo.git(&["checkout", "-b", "feat/team-beta"])
        .assert_success();
    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        DELETE WHERE {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:legacy> ?p ?o .
            }
        };
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> skos:altLabel "Checkout" ;
                    skos:prefLabel "Paiements"@fr .
                <urn:grafr:concept:payouts> a skos:Concept ;
                    skos:prefLabel "Payouts" ;
                    skos:broader <urn:grafr:concept:payments> ;
                    gr:curationState "curated" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all("feat(beta): delete legacy concept and add payouts concept");

    // Real `git merge` must invoke `grafr merge-driver` and merge semantically with zero conflict markers.
    repo.git(&["merge", "--no-edit", "feat/team-alpha"])
        .assert_success();

    let merged_vocab_raw = repo.read_file(".grafr/vocabulary.ttl");
    let prefix_lines: Vec<&str> = merged_vocab_raw
        .lines()
        .filter(|line| line.starts_with("@prefix "))
        .collect();
    assert!(!prefix_lines.is_empty());
    let mut sorted_prefixes = prefix_lines.clone();
    sorted_prefixes.sort_unstable();
    assert_eq!(
        prefix_lines, sorted_prefixes,
        "merged vocabulary.ttl prefixes must be canonically sorted"
    );

    let triples = parse_zero_blank_turtle("vocabulary.ttl", &merged_vocab_raw);

    // `legacy` deleted cleanly by Branch B.
    assert!(
        !triples.iter().any(|t| match &t.subject {
            NamedOrBlankNode::NamedNode(n) => n.as_str() == "urn:grafr:concept:legacy",
            NamedOrBlankNode::BlankNode(_) => false,
        }),
        "deleted Domain Concept urn:grafr:concept:legacy must remain removed after merge"
    );

    // Reload daemon and verify merged Domain Concepts via SPARQL at the Control-Plane seam.
    repo.run_grafr(&["init"]).assert_success();
    let payments_state = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?state WHERE {
                GRAPH <urn:grafr:graph:vocabulary> {
                    <urn:grafr:concept:payments> gr:curationState ?state .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    let states = payments_state["results"]["bindings"]
        .as_array()
        .expect("bindings");
    assert_eq!(
        states.len(),
        1,
        "payments must have a single superseded curationState"
    );
    assert_eq!(states[0]["state"]["value"], "curated");

    let alt_labels_json = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
            SELECT ?alt WHERE {
                GRAPH <urn:grafr:graph:vocabulary> {
                    <urn:grafr:concept:payments> skos:altLabel ?alt .
                }
            }
            ORDER BY ?alt
            "#,
        ])
        .assert_success()
        .stdout_json();
    let alts: Vec<&str> = alt_labels_json["results"]["bindings"]
        .as_array()
        .expect("altLabel bindings")
        .iter()
        .map(|row| row["alt"]["value"].as_str().expect("alt value"))
        .collect();
    assert_eq!(alts, vec!["Billing", "Checkout"]);

    let concepts_json = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
            SELECT ?c WHERE {
                GRAPH <urn:grafr:graph:vocabulary> {
                    ?c a skos:Concept .
                }
            }
            ORDER BY ?c
            "#,
        ])
        .assert_success()
        .stdout_json();
    let concepts: Vec<&str> = concepts_json["results"]["bindings"]
        .as_array()
        .expect("concept bindings")
        .iter()
        .map(|row| row["c"]["value"].as_str().expect("concept IRI"))
        .collect();
    assert_eq!(
        concepts,
        vec![
            "urn:grafr:concept:orders",
            "urn:grafr:concept:payment-gateway",
            "urn:grafr:concept:payments",
            "urn:grafr:concept:payouts",
        ]
    );
}

#[test]
fn git_merge_cleanly_merges_sharded_semantic_bindings_and_change_operations_across_branches() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:auth> a skos:Concept ;
                    skos:prefLabel "Authentication" ;
                    gr:curationState "curated" .
                <urn:grafr:concept:payments> a skos:Concept ;
                    skos:prefLabel "Payments" ;
                    gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:billing/checkout.rs#charge> ;
                    gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:interfaceFingerprint "blake3:charge-v0" ;
                    gr:curationState "inferred" .
                <urn:grafr:binding:shared-promote> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:billing/checkout.rs#authorize> ;
                    gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:interfaceFingerprint "blake3:authz-v0" ;
                    gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:require-entity:obsolete> a gr:RequireEntity ;
                    gr:intentPrompt "Temporary plan item to be retired" .
                <urn:grafr:plan:require-entity:keep> a gr:RequireEntity ;
                    gr:intentPrompt "Standing plan item kept by both branches" .
            }
        }
        "#,
    ])
    .assert_success();
    assert!(
        !repo.grafr_dir().join("semantic/auth.trig").exists(),
        "auth.trig shard must not exist at merge base so concurrent creation tests add/add merge"
    );
    repo.git_commit_all("chore: seed base billing semantic bindings and change plan");

    // Branch A:
    // - Promotes `binding:charge` curationState -> "curated" (leaving fingerprint at v0)
    // - Convergently promotes `binding:shared-promote` curationState -> "curated"
    // - Adds `binding:invoice` in `billing.trig`
    // - Newly creates `semantic/auth.trig` with `binding:login`
    // - Removes `plan:require-entity:obsolete` and adds `plan:require-entity:refund` in `desired.trig`
    repo.git(&["checkout", "-b", "feat/branch-a"])
        .assert_success();
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        DELETE DATA {
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> gr:curationState "inferred" .
                <urn:grafr:binding:shared-promote> gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:require-entity:obsolete> a gr:RequireEntity ;
                    gr:intentPrompt "Temporary plan item to be retired" .
            }
        };
        INSERT DATA {
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> gr:curationState "curated" .
                <urn:grafr:binding:shared-promote> gr:curationState "curated" .
                <urn:grafr:binding:invoice> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:billing/invoice.rs#issue> ;
                    gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:interfaceFingerprint "blake3:invoice-v1" ;
                    gr:curationState "curated" .
                <urn:grafr:binding:login> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:auth/session.rs#login> ;
                    gr:boundConcept <urn:grafr:concept:auth> ;
                    gr:interfaceFingerprint "blake3:login-v1" ;
                    gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:require-entity:refund> a gr:RequireEntity ;
                    gr:intentPrompt "Add idempotent refund endpoint" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all("feat(a): curate charge, add invoice & login bindings, update plan");

    // Branch B (from `main`):
    // - Updates `binding:charge` interfaceFingerprint -> "blake3:charge-v1" (leaving curationState at inferred)
    // - Convergently promotes `binding:shared-promote` curationState -> "curated"
    // - Adds `binding:capture` in `billing.trig`
    // - Independently creates `semantic/auth.trig` with `binding:logout` (add/add on auth.trig!)
    // - Adds `plan:forbid-relation:no-direct-db` in `desired.trig`
    repo.git(&["checkout", "main"]).assert_success();
    repo.git(&["checkout", "-b", "feat/branch-b"])
        .assert_success();
    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        DELETE DATA {
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> gr:interfaceFingerprint "blake3:charge-v0" .
                <urn:grafr:binding:shared-promote> gr:curationState "inferred" .
            }
        };
        INSERT DATA {
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> gr:interfaceFingerprint "blake3:charge-v1" .
                <urn:grafr:binding:shared-promote> gr:curationState "curated" .
                <urn:grafr:binding:capture> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:billing/capture.rs#settle> ;
                    gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:interfaceFingerprint "blake3:capture-v1" ;
                    gr:curationState "inferred" .
                <urn:grafr:binding:logout> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:auth/session.rs#logout> ;
                    gr:boundConcept <urn:grafr:concept:auth> ;
                    gr:interfaceFingerprint "blake3:logout-v1" ;
                    gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:forbid-relation:no-direct-db> a gr:ForbidRelation ;
                    gr:intentPrompt "Forbid HTTP handlers from querying SQL tables directly" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all(
        "feat(b): update charge fingerprint, add capture & logout bindings, add forbid op",
    );

    // Merge Branch A into Branch B via real `git merge`.
    repo.git(&["merge", "--no-edit", "feat/branch-a"])
        .assert_success();

    let billing_quads = parse_zero_blank_trig(
        "semantic/billing.trig",
        &repo.read_file(".grafr/semantic/billing.trig"),
    );
    let auth_quads = parse_zero_blank_trig(
        "semantic/auth.trig",
        &repo.read_file(".grafr/semantic/auth.trig"),
    );
    let desired_quads =
        parse_zero_blank_trig("desired.trig", &repo.read_file(".grafr/desired.trig"));
    assert!(!billing_quads.is_empty());
    assert_eq!(
        auth_quads.len(),
        10,
        "both login and logout bindings must merge in auth.trig"
    );
    assert_eq!(
        desired_quads.len(),
        6,
        "3 remaining Change Operations (2 quads each) must exist in desired.trig"
    );

    // Reload daemon and verify merged Semantic Bindings & Change Operations via SPARQL.
    repo.run_grafr(&["init"]).assert_success();

    let charge_json = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?state ?fp WHERE {
                GRAPH <urn:grafr:graph:semantic> {
                    <urn:grafr:binding:charge> gr:curationState ?state ;
                        gr:interfaceFingerprint ?fp .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    let charge_rows = charge_json["results"]["bindings"].as_array().unwrap();
    assert_eq!(charge_rows.len(), 1);
    assert_eq!(charge_rows[0]["state"]["value"], "curated");
    assert_eq!(charge_rows[0]["fp"]["value"], "blake3:charge-v1");

    let all_bindings_json = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?b WHERE {
                GRAPH <urn:grafr:graph:semantic> { ?b a gr:SemanticBinding . }
            }
            ORDER BY ?b
            "#,
        ])
        .assert_success()
        .stdout_json();
    let binding_iris: Vec<&str> = all_bindings_json["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["b"]["value"].as_str().unwrap())
        .collect();
    assert_eq!(
        binding_iris,
        vec![
            "urn:grafr:binding:capture",
            "urn:grafr:binding:charge",
            "urn:grafr:binding:invoice",
            "urn:grafr:binding:login",
            "urn:grafr:binding:logout",
            "urn:grafr:binding:shared-promote",
        ]
    );

    let plan_ops_json = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            SELECT ?op WHERE {
                GRAPH <urn:grafr:graph:desired> { ?op a ?kind . }
            }
            ORDER BY ?op
            "#,
        ])
        .assert_success()
        .stdout_json();
    let op_iris: Vec<&str> = plan_ops_json["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["op"]["value"].as_str().unwrap())
        .collect();
    assert_eq!(
        op_iris,
        vec![
            "urn:grafr:plan:forbid-relation:no-direct-db",
            "urn:grafr:plan:require-entity:keep",
            "urn:grafr:plan:require-entity:refund",
        ]
    );

    // Also verify direct 3-argument CLI invocation `grafr merge-driver %O %A %B` (without `%P` and without file extensions).
    let extless_o = repo.write_file(".merge_probe_O", "");
    let extless_a = repo.write_file(
        ".merge_probe_A",
        "@prefix gr: <https://grafr.dev/ontology/core#> .\n<urn:grafr:graph:desired> {\n    <urn:grafr:plan:op:a> a gr:RequireEntity .\n}\n",
    );
    let extless_b = repo.write_file(
        ".merge_probe_B",
        "@prefix gr: <https://grafr.dev/ontology/core#> .\n<urn:grafr:graph:desired> {\n    <urn:grafr:plan:op:b> a gr:ForbidRelation .\n}\n",
    );
    repo.run_grafr(&[
        "merge-driver",
        extless_o.to_str().unwrap(),
        extless_a.to_str().unwrap(),
        extless_b.to_str().unwrap(),
    ])
    .assert_success();
    let merged_extless = parse_zero_blank_trig(".merge_probe_A", &repo.read_file(".merge_probe_A"));
    assert_eq!(merged_extless.len(), 2);
}

#[test]
fn git_merge_exits_nonzero_with_diagnostics_and_deterministic_conflict_report_on_functional_contradictions()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();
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
                    gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:billing/checkout.rs#charge> ;
                    gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:interfaceFingerprint "blake3:base-fp" ;
                    gr:curationState "curated" .
                <urn:grafr:binding:disputed> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:billing/checkout.rs#legacy_hook> ;
                    gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:interfaceFingerprint "blake3:disputed-v0" ;
                    gr:curationState "inferred" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all("chore: seed base concepts and bindings for conflict scenarios");

    // Branch A (`feat/conflict-a`):
    // 1. Changes `payments` skos:prefLabel -> "Payment Processing"
    // 2. Changes `binding:charge` gr:interfaceFingerprint -> "blake3:branch-a-fp"
    // 3. Promotes `binding:disputed` gr:curationState -> "curated"
    // 4. Adds `binding:new-collision` with non-ancestral gr:curationState "curated"
    repo.git(&["checkout", "-b", "feat/conflict-a"])
        .assert_success();
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        DELETE DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> skos:prefLabel "Payments" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> gr:interfaceFingerprint "blake3:base-fp" .
                <urn:grafr:binding:disputed> gr:curationState "inferred" .
            }
        };
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> skos:prefLabel "Payment Processing" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> gr:interfaceFingerprint "blake3:branch-a-fp" .
                <urn:grafr:binding:disputed> gr:curationState "curated" .
                <urn:grafr:binding:new-collision> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:billing/checkout.rs#refund> ;
                    gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:interfaceFingerprint "blake3:new-v1" ;
                    gr:curationState "curated" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all("feat(conflict-a): conflicting functional mutations");

    // Branch B (`feat/conflict-b` from `main`):
    // 1. Changes `payments` skos:prefLabel -> "Billing & Invoicing"
    // 2. Changes `binding:charge` gr:interfaceFingerprint -> "blake3:branch-b-fp"
    // 3. Deletes `binding:disputed` completely (modify-vs-delete contradiction!)
    // 4. Adds `binding:new-collision` with incompatible non-ancestral gr:curationState "inferred"
    repo.git(&["checkout", "main"]).assert_success();
    repo.git(&["checkout", "-b", "feat/conflict-b"])
        .assert_success();
    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        DELETE DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> skos:prefLabel "Payments" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> gr:interfaceFingerprint "blake3:base-fp" .
            }
        };
        DELETE WHERE {
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:disputed> ?p ?o .
            }
        };
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> skos:prefLabel "Billing & Invoicing" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> gr:interfaceFingerprint "blake3:branch-b-fp" .
                <urn:grafr:binding:new-collision> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:billing/checkout.rs#refund> ;
                    gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:interfaceFingerprint "blake3:new-v1" ;
                    gr:curationState "inferred" .
            }
        }
        "#,
    ])
    .assert_success();
    repo.git_commit_all("feat(conflict-b): contradictory functional mutations");

    // First conflicted merge run.
    let merge_first = repo.git(&["merge", "--no-edit", "feat/conflict-a"]);
    merge_first.assert_failure();

    let combined_diag = format!("{}\n{}", merge_first.stdout, merge_first.stderr);
    assert!(
        combined_diag.contains("urn:grafr:binding:charge")
            && combined_diag.contains("interfaceFingerprint"),
        "expected diagnostic output naming conflicting SemanticBinding fingerprint, got:\n{combined_diag}"
    );
    assert!(
        combined_diag.contains("urn:grafr:binding:new-collision")
            && combined_diag.contains("curationState"),
        "expected diagnostic output naming conflicting curationState, got:\n{combined_diag}"
    );
    assert!(
        combined_diag.contains("urn:grafr:binding:disputed"),
        "expected diagnostic output naming modify-vs-delete SemanticBinding conflict, got:\n{combined_diag}"
    );
    assert!(
        combined_diag.contains("urn:grafr:concept:payments") && combined_diag.contains("prefLabel"),
        "expected diagnostic output naming conflicting Domain Concept prefLabel, got:\n{combined_diag}"
    );

    // Git index must mark both conflicted RDF files as unmerged (`UU`).
    let status = repo
        .git(&["status", "--porcelain"])
        .assert_success()
        .stdout
        .clone();
    assert!(
        status
            .lines()
            .any(|l| l.starts_with("UU ") && l.ends_with(".grafr/vocabulary.ttl")),
        "expected UU unmerged status for .grafr/vocabulary.ttl, got:\n{status}"
    );
    assert!(
        status
            .lines()
            .any(|l| l.starts_with("UU ") && l.ends_with(".grafr/semantic/billing.trig")),
        "expected UU unmerged status for .grafr/semantic/billing.trig, got:\n{status}"
    );

    let vocab_report_first = repo.read_file(".grafr/vocabulary.ttl");
    let billing_report_first = repo.read_file(".grafr/semantic/billing.trig");

    // Conflict reports must carry clear conflict details and fail Turtle/TriG parse until resolved.
    assert!(vocab_report_first.contains("<<<<<<<") && vocab_report_first.contains(">>>>>>>"));
    assert!(vocab_report_first.contains("urn:grafr:concept:payments"));
    assert!(vocab_report_first.contains("Billing & Invoicing"));
    assert!(vocab_report_first.contains("Payment Processing"));
    assert!(
        TurtleParser::new()
            .for_slice(vocab_report_first.as_bytes())
            .any(|r| r.is_err()),
        "unresolved conflict report in vocabulary.ttl must not parse silently as clean Turtle"
    );

    assert!(billing_report_first.contains("<<<<<<<") && billing_report_first.contains(">>>>>>>"));
    assert!(billing_report_first.contains("blake3:branch-b-fp"));
    assert!(billing_report_first.contains("blake3:branch-a-fp"));
    assert!(billing_report_first.contains("urn:grafr:binding:new-collision"));
    assert!(billing_report_first.contains("urn:grafr:binding:disputed"));
    assert!(
        TriGParser::new()
            .for_slice(billing_report_first.as_bytes())
            .any(|r| r.is_err()),
        "unresolved conflict report in billing.trig must not parse silently as clean TriG"
    );

    // Abort and repeat `git merge` to prove the conflict reports are 100% byte-for-byte deterministic.
    repo.git(&["merge", "--abort"]).assert_success();
    repo.git(&["merge", "--no-edit", "feat/conflict-a"])
        .assert_failure();
    assert_eq!(
        vocab_report_first,
        repo.read_file(".grafr/vocabulary.ttl"),
        "vocabulary.ttl conflict report must be byte-for-byte deterministic across runs"
    );
    assert_eq!(
        billing_report_first,
        repo.read_file(".grafr/semantic/billing.trig"),
        "billing.trig conflict report must be byte-for-byte deterministic across runs"
    );
    repo.git(&["merge", "--abort"]).assert_success();

    // Anonymous blank identifiers in merge inputs must also fail with exit code < 128 and clear diagnostics.
    let blank_o = repo.write_file(".blank_O.ttl", "");
    let blank_a = repo.write_file(
        ".blank_A.ttl",
        "@prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n_:anon a skos:Concept .\n",
    );
    let blank_b = repo.write_file(".blank_B.ttl", "");
    let blank_out = repo.run_grafr(&[
        "merge-driver",
        blank_o.to_str().unwrap(),
        blank_a.to_str().unwrap(),
        blank_b.to_str().unwrap(),
    ]);
    blank_out.assert_failure();
    assert_eq!(blank_out.exit_code, Some(1));
    assert!(
        blank_out.stderr.contains("blank"),
        "expected blank-node rejection diagnostic on stderr, got: {}",
        blank_out.stderr
    );
}

#[test]
fn clean_git_merges_are_byte_identical_in_both_merge_directions_across_linked_worktrees() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();
    repo.git_commit_all("chore: initial grafr scaffold");

    // Branch A adds custom `@prefix ext: <https://alpha.example/ns#>`, a custom Domain Concept,
    // a new SHACL shape in `shapes/architecture.shacl.ttl`, and a Semantic Binding.
    repo.git(&["checkout", "-b", "feat/dir-a"]).assert_success();
    let vocab_a = format!(
        "{}\n@prefix alpha: <https://alpha.example/vocab#> .\n@prefix ext: <https://zeta-team.example/ext#> .\n\n<urn:grafr:concept:alpha> a skos:Concept ;\n    skos:prefLabel \"Alpha\" ;\n    alpha:team \"Platform\" ;\n    ext:tag \"z\" .\n",
        repo.read_file(".grafr/vocabulary.ttl").trim_end()
    );
    repo.write_file(".grafr/vocabulary.ttl", vocab_a);
    let shapes_a = format!(
        "{}\n<https://grafr.dev/ontology/core#AlphaRuleShape> a sh:NodeShape ;\n    sh:targetClass gr:Module .\n",
        repo.read_file(".grafr/shapes/architecture.shacl.ttl")
            .trim_end()
    );
    repo.write_file(".grafr/shapes/architecture.shacl.ttl", shapes_a);
    repo.git_commit_all("feat(dir-a): alpha vocabulary and shape additions");

    // Branch B (from `main`) adds custom `@prefix beta:` and `@prefix ext: <https://alpha-team.example/ext#>`,
    // a different Domain Concept, and a distinct SHACL shape in `shapes/architecture.shacl.ttl`.
    repo.git(&["checkout", "main"]).assert_success();
    repo.git(&["checkout", "-b", "feat/dir-b"]).assert_success();
    let vocab_b = format!(
        "{}\n@prefix beta: <https://beta.example/vocab#> .\n@prefix ext: <https://alpha-team.example/ext#> .\n\n<urn:grafr:concept:beta> a skos:Concept ;\n    skos:prefLabel \"Beta\" ;\n    beta:team \"Payments\" ;\n    ext:tag \"a\" .\n",
        repo.read_file(".grafr/vocabulary.ttl").trim_end()
    );
    repo.write_file(".grafr/vocabulary.ttl", vocab_b);
    let shapes_b = format!(
        "{}\n<https://grafr.dev/ontology/core#BetaRuleShape> a sh:NodeShape ;\n    sh:targetClass gr:Endpoint .\n",
        repo.read_file(".grafr/shapes/architecture.shacl.ttl")
            .trim_end()
    );
    repo.write_file(".grafr/shapes/architecture.shacl.ttl", shapes_b);
    repo.git_commit_all("feat(dir-b): beta vocabulary and shape additions");

    // Merge `feat/dir-b` into `feat/dir-a` in one linked worktree, and `feat/dir-a` into `feat/dir-b` in another.
    let wt_ab = ws.add_worktree("merge-a-into-b");
    wt_ab
        .git(&["reset", "--hard", "feat/dir-a"])
        .assert_success();
    wt_ab
        .git(&["merge", "--no-edit", "feat/dir-b"])
        .assert_success();

    let wt_ba = ws.add_worktree("merge-b-into-a");
    wt_ba
        .git(&["reset", "--hard", "feat/dir-b"])
        .assert_success();
    wt_ba
        .git(&["merge", "--no-edit", "feat/dir-a"])
        .assert_success();

    for tracked in [
        ".grafr/vocabulary.ttl",
        ".grafr/shapes/architecture.shacl.ttl",
        ".grafr/desired.trig",
        ".grafr/ontology.ttl",
    ] {
        let content_ab = wt_ab.read_file(tracked);
        let content_ba = wt_ba.read_file(tracked);
        assert_eq!(
            content_ab, content_ba,
            "3-way semantic merge of {tracked} must be strictly commutative byte-for-byte"
        );
    }
}
