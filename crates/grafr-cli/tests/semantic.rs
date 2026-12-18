use std::collections::BTreeMap;

use grafr_test_support::{TestWorkspace, WorktreeHandle};
use oxrdf::{GraphName, NamedOrBlankNode, Term};
use oxttl::{TriGParser, TurtleParser};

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

fn assert_no_blank_nodes_in_trig(path_label: &str, raw: &str) -> Vec<oxrdf::Quad> {
    assert!(
        !raw.contains("_:"),
        "{path_label} must not contain anonymous blank identifier syntax '_:'"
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

#[allow(dead_code)]
fn assert_no_blank_nodes_in_turtle(path_label: &str, raw: &str) -> Vec<oxrdf::Triple> {
    assert!(
        !raw.contains("_:"),
        "{path_label} must not contain anonymous blank identifier syntax '_:'"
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
fn interface_fingerprint_ignores_internal_body_edits_and_flags_semantic_drift_on_contract_changes()
{
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "billing-svc"
version = "0.1.0"
edition = "2024"
"#,
    );
    repo.write_file("src/lib.rs", "pub mod billing;\npub mod ledger;\n");
    repo.write_file(
        "src/ledger.rs",
        r#"pub fn record_entry(amount_cents: i64) -> bool {
    amount_cents > 0
}

pub fn audit_entry(amount_cents: i64) {
    let _ = amount_cents;
}
"#,
    );
    repo.write_file(
        "src/billing.rs",
        r#"use crate::ledger;

pub struct CheckoutService;

impl CheckoutService {
    pub fn charge(&self, amount_cents: i64, notifier: &dyn Notifier) -> bool {
        if amount_cents <= 0 {
            return false;
        }
        notifier.send_receipt(amount_cents);
        ledger::record_entry(amount_cents)
    }
}

pub trait Notifier {
    fn send_receipt(&self, amount_cents: i64);
}
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    let charge_iri = "urn:grafr:entity:src/billing.rs#CheckoutService::charge";
    let actual_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?fp ?body WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{charge_iri}> gr:interfaceFingerprint ?fp ;
                        gr:bodyDigest ?body .
                }}
            }}
            "#
        ),
    );
    assert_eq!(actual_rows.len(), 1);
    let initial_fp = actual_rows[0]["fp"].clone();
    let initial_body = actual_rows[0]["body"].clone();
    assert!(initial_fp.starts_with("blake3:"));

    // Bind `CheckoutService::charge` to a Curated `DomainConcept` anchored on its initial Interface Fingerprint.
    let binding_iri_node =
        grafr_core::iri::semantic_binding_iri(charge_iri, "urn:grafr:concept:billing");
    let binding_iri = binding_iri_node.as_str();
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
                    <urn:grafr:concept:billing> a skos:Concept ;
                        skos:prefLabel "Billing" ;
                        gr:curationState "curated" .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{binding_iri}> a gr:SemanticBinding ;
                        gr:subjectEntity <{charge_iri}> ;
                        gr:boundConcept <urn:grafr:concept:billing> ;
                        gr:interfaceFingerprint "{initial_fp}" ;
                        gr:curationState "curated" ;
                        gr:driftState "verified" .
                    <{charge_iri}> gr:implementsConcept <urn:grafr:concept:billing> .
                }}
            }}
            "#
        ),
    ])
    .assert_success();

    // Commit canonical files so `git diff` tracks any unwanted `.grafr/semantic/*.trig` churn.
    repo.git_commit_all("chore: initial curated semantic binding for CheckoutService::charge");
    let baseline_trig = repo.read_file(".grafr/semantic/src.trig");
    assert_no_blank_nodes_in_trig("semantic/src.trig", &baseline_trig);

    // 1. Edit ONLY the internal implementation body (plus an unbound heuristic receiver call).
    // Public signature and outbound `Resolved` relations (`Notifier::send_receipt`, `ledger::record_entry`) stay unchanged.
    repo.write_file(
        "src/billing.rs",
        r#"use crate::ledger;

pub struct CheckoutService;

impl CheckoutService {
    pub fn charge(&self, amount_cents: i64, notifier: &dyn Notifier) -> bool {
        // Internal guard threshold & local calculation refactor
        let fee_adjusted = amount_cents.saturating_sub(25);
        if fee_adjusted < 100 || fee_adjusted > 50_000_000 {
            telemetry_sink.record_rejected_attempt(fee_adjusted);
            return false;
        }
        notifier.send_receipt(fee_adjusted);
        ledger::record_entry(fee_adjusted)
    }
}

pub trait Notifier {
    fn send_receipt(&self, amount_cents: i64);
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();

    let body_edit_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?fp ?body ?drift WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{charge_iri}> gr:interfaceFingerprint ?fp ;
                        gr:bodyDigest ?body .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{binding_iri}> gr:driftState ?drift .
                }}
            }}
            "#
        ),
    );
    assert_eq!(body_edit_rows.len(), 1);
    assert_eq!(
        body_edit_rows[0]["fp"], initial_fp,
        "Interface Fingerprint must stay unchanged across internal body and heuristic call edits"
    );
    assert_ne!(
        body_edit_rows[0]["body"], initial_body,
        "local bodyDigest must reflect internal body edits"
    );
    assert_eq!(body_edit_rows[0]["drift"], "verified");

    // Verify ZERO `.grafr/semantic/*.trig` Git diff after body-only edit!
    repo.git(&["diff", "--exit-code", ".grafr/semantic"])
        .assert_success();
    assert_eq!(repo.read_file(".grafr/semantic/src.trig"), baseline_trig);

    // 2. Add a new outbound `Resolved` Structural Relation (`ledger::audit_entry`) without changing the function signature.
    repo.write_file(
        "src/billing.rs",
        r#"use crate::ledger;

pub struct CheckoutService;

impl CheckoutService {
    pub fn charge(&self, amount_cents: i64, notifier: &dyn Notifier) -> bool {
        let _ = notifier;
        ledger::audit_entry(amount_cents);
        ledger::record_entry(amount_cents)
    }
}

pub trait Notifier {
    fn send_receipt(&self, amount_cents: i64);
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();

    let dep_drift_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?actualFp ?boundFp ?drift WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{charge_iri}> gr:interfaceFingerprint ?actualFp .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{binding_iri}> gr:interfaceFingerprint ?boundFp ;
                        gr:driftState ?drift .
                }}
            }}
            "#
        ),
    );
    assert_eq!(dep_drift_rows.len(), 1);
    assert_ne!(dep_drift_rows[0]["actualFp"], initial_fp);
    assert_eq!(dep_drift_rows[0]["boundFp"], initial_fp);
    assert_eq!(
        dep_drift_rows[0]["drift"], "drifted",
        "changing outbound Resolved Structural Relations must mark Semantic Binding as drifted"
    );
    let drifted_trig = repo.read_file(".grafr/semantic/src.trig");
    assert_no_blank_nodes_in_trig("semantic/src.trig", &drifted_trig);
    assert!(drifted_trig.contains("\"drifted\""));

    // 3. Revert outbound dependency back, then change public signature -> must transition verified -> drifted.
    repo.write_file(
        "src/billing.rs",
        r#"use crate::ledger;

pub struct CheckoutService;

impl CheckoutService {
    pub fn charge(&self, amount_cents: i64, notifier: &dyn Notifier) -> bool {
        notifier.send_receipt(amount_cents);
        ledger::record_entry(amount_cents)
    }
}

pub trait Notifier {
    fn send_receipt(&self, amount_cents: i64);
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();
    let restored_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?drift WHERE {{
                GRAPH <urn:grafr:graph:semantic> {{
                    <{binding_iri}> gr:driftState ?drift .
                }}
            }}
            "#
        ),
    );
    assert_eq!(restored_rows[0]["drift"], "verified");

    // Change public signature (`currency: &str` added).
    repo.write_file(
        "src/billing.rs",
        r#"use crate::ledger;

pub struct CheckoutService;

impl CheckoutService {
    pub fn charge(&self, amount_cents: i64, currency: &str, notifier: &dyn Notifier) -> bool {
        let _ = (currency, notifier);
        ledger::record_entry(amount_cents)
    }
}

pub trait Notifier {
    fn send_receipt(&self, amount_cents: i64);
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();
    let sig_drift_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?drift WHERE {{
                GRAPH <urn:grafr:graph:semantic> {{
                    <{binding_iri}> gr:driftState ?drift .
                }}
            }}
            "#
        ),
    );
    assert_eq!(
        sig_drift_rows[0]["drift"], "drifted",
        "changing public function signature must mark Semantic Binding as drifted"
    );
}

#[test]
fn file_moves_and_renames_relocate_semantic_bindings_across_directory_shards_using_local_cache_digests()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "relocation-svc"
version = "0.1.0"
edition = "2024"
"#,
    );
    repo.write_file(
        "billing/checkout.rs",
        r#"pub struct CheckoutService;

pub fn validate_cents(amount_cents: i64) -> bool {
    amount_cents >= 50 && amount_cents <= 25_000_000
}

impl CheckoutService {
    pub fn charge(&self, amount_cents: i64) -> bool {
        if !validate_cents(amount_cents) {
            return false;
        }
        let settled = amount_cents - 10;
        settled > 0
    }
}
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    let old_entity_iri = "urn:grafr:entity:billing/checkout.rs#CheckoutService::charge";
    let concept_iri = "urn:grafr:concept:payments";
    let old_binding_node = grafr_core::iri::semantic_binding_iri(old_entity_iri, concept_iri);
    let old_binding_iri = old_binding_node.as_str();

    let meta_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?fp ?body WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{old_entity_iri}> gr:interfaceFingerprint ?fp ;
                        gr:bodyDigest ?body .
                }}
            }}
            "#
        ),
    );
    assert_eq!(meta_rows.len(), 1);
    let old_fp = meta_rows[0]["fp"].clone();
    let old_body_digest = meta_rows[0]["body"].clone();

    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            PREFIX prov: <http://www.w3.org/ns/prov#>
            PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
            INSERT DATA {{
                GRAPH <urn:grafr:graph:vocabulary> {{
                    <{concept_iri}> a skos:Concept ;
                        skos:prefLabel "Payments" ;
                        gr:curationState "curated" .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{old_binding_iri}> a gr:SemanticBinding ;
                        gr:subjectEntity <{old_entity_iri}> ;
                        gr:boundConcept <{concept_iri}> ;
                        gr:interfaceFingerprint "{old_fp}" ;
                        gr:curationState "curated" ;
                        gr:driftState "verified" ;
                        prov:wasAttributedTo <urn:grafr:agent:human:architect> .
                    <{old_entity_iri}> gr:implementsConcept <{concept_iri}> .
                }}
            }}
            "#
        ),
    ])
    .assert_success();

    assert!(repo.grafr_dir().join("semantic/billing.trig").is_file());
    // Body digests must stay strictly inside `.grafr/db/` (never exported to Git-tracked RDF files).
    for tracked in [
        ".grafr/ontology.ttl",
        ".grafr/vocabulary.ttl",
        ".grafr/desired.trig",
        ".grafr/semantic/billing.trig",
    ] {
        let raw = repo.read_file(tracked);
        assert!(
            !raw.contains(&old_body_digest) && !raw.contains("bodyDigest:\"blake3:"),
            "Git-tracked {tracked} must never export local implementation body digests"
        );
    }

    // 1. Stop daemon, move `billing/checkout.rs` -> `payments/service.rs` across top-level directories,
    // and re-index (verifying `.grafr/db/` persisted previous entity digests across daemon restarts).
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    let moved_contents = repo.read_file("billing/checkout.rs");
    std::fs::remove_file(repo.path().join("billing/checkout.rs")).expect("remove old file");
    std::fs::remove_dir(repo.path().join("billing")).expect("remove old billing dir");
    repo.write_file("payments/service.rs", moved_contents);

    repo.run_grafr(&["index"]).assert_success();

    assert!(
        !repo.grafr_dir().join("semantic/billing.trig").exists(),
        "old billing.trig shard must be removed once bindings relocate to payments/"
    );
    let payments_trig_path = repo.grafr_dir().join("semantic/payments.trig");
    assert!(
        payments_trig_path.is_file(),
        "relocated binding must write through to .grafr/semantic/payments.trig"
    );
    let payments_trig = repo.read_file(".grafr/semantic/payments.trig");
    assert_no_blank_nodes_in_trig("semantic/payments.trig", &payments_trig);

    let new_entity_iri = "urn:grafr:entity:payments/service.rs#CheckoutService::charge";
    let expected_new_binding_node =
        grafr_core::iri::semantic_binding_iri(new_entity_iri, concept_iri);
    let expected_new_binding = expected_new_binding_node.as_str();

    let relocated_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?binding ?subject ?state ?drift ?boundFp ?actualFp WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{new_entity_iri}> gr:interfaceFingerprint ?actualFp .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    ?binding a gr:SemanticBinding ;
                        gr:boundConcept <{concept_iri}> ;
                        gr:subjectEntity ?subject ;
                        gr:curationState ?state ;
                        gr:driftState ?drift ;
                        gr:interfaceFingerprint ?boundFp .
                    <{new_entity_iri}> gr:implementsConcept <{concept_iri}> .
                }}
            }}
            "#
        ),
    );
    assert_eq!(relocated_rows.len(), 1);
    assert_eq!(relocated_rows[0]["binding"], expected_new_binding);
    assert_eq!(relocated_rows[0]["subject"], new_entity_iri);
    assert_eq!(relocated_rows[0]["state"], "curated");
    assert_eq!(
        relocated_rows[0]["drift"], "verified",
        "pure file move with unchanged public contract must remain verified (not falsely drifted)"
    );
    assert_eq!(
        relocated_rows[0]["boundFp"], relocated_rows[0]["actualFp"],
        "relocated verified binding must update interfaceFingerprint for co-relocated intra-file dependencies"
    );

    let stale_impl_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            &format!(
                "PREFIX gr: <https://grafr.dev/ontology/core#> ASK {{ GRAPH <urn:grafr:graph:semantic> {{ <{old_entity_iri}> ?p ?o }} }}"
            ),
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(stale_impl_ask["boolean"], false);

    // 2. Rename `payments/service.rs` -> `payments/processor.rs` AND modify `charge` public signature simultaneously
    // while keeping its implementation body identical -> must still relocate via local bodyDigest AND flag `drifted`!
    std::fs::remove_file(repo.path().join("payments/service.rs")).expect("remove service.rs");
    repo.write_file(
        "payments/processor.rs",
        r#"pub struct CheckoutService;

pub fn validate_cents(amount_cents: i64) -> bool {
    amount_cents >= 50 && amount_cents <= 25_000_000
}

impl CheckoutService {
    pub fn charge(&self, amount_cents: i64, allow_overdraft: bool) -> bool {
        if !validate_cents(amount_cents) {
            return false;
        }
        let settled = amount_cents - 10;
        settled > 0
    }
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();

    let moved_drifted_entity = "urn:grafr:entity:payments/processor.rs#CheckoutService::charge";
    let expected_drifted_binding =
        grafr_core::iri::semantic_binding_iri(moved_drifted_entity, concept_iri);
    let moved_drifted_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?binding ?state ?drift WHERE {{
                GRAPH <urn:grafr:graph:semantic> {{
                    ?binding a gr:SemanticBinding ;
                        gr:subjectEntity <{moved_drifted_entity}> ;
                        gr:boundConcept <{concept_iri}> ;
                        gr:curationState ?state ;
                        gr:driftState ?drift .
                    <{moved_drifted_entity}> gr:implementsConcept <{concept_iri}> .
                }}
            }}
            "#
        ),
    );
    assert_eq!(moved_drifted_rows.len(), 1);
    assert_eq!(
        moved_drifted_rows[0]["binding"],
        expected_drifted_binding.as_str()
    );
    assert_eq!(moved_drifted_rows[0]["state"], "curated");
    assert_eq!(moved_drifted_rows[0]["drift"], "drifted");
}

#[test]
fn daemon_live_watcher_incrementally_reindexes_edits_relocates_moves_reloads_on_git_branch_switch_and_allows_idle_shutdown()
 {
    use std::thread;
    use std::time::{Duration, Instant};

    let wait_until = |timeout: Duration, mut pred: Box<dyn FnMut() -> bool>| -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return true;
            }
            thread::sleep(Duration::from_millis(30));
        }
        pred()
    };

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "watcher-svc"
version = "0.1.0"
edition = "2024"
"#,
    );
    repo.write_file(
        "billing/checkout.rs",
        r#"pub fn charge(amount_cents: i64) -> bool {
    amount_cents >= 100
}
"#,
    );

    repo.run_grafr(&["init"]).assert_success();
    let initial_status = repo
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json();
    let daemon_pid = initial_status["pid"].as_u64().expect("daemon pid") as u32;

    let charge_iri = "urn:grafr:entity:billing/checkout.rs#charge";
    let charge_fp = sparql_rows(
        repo,
        &format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?fp WHERE {{ GRAPH <urn:grafr:graph:actual> {{ <{charge_iri}> gr:interfaceFingerprint ?fp }} }}"
        ),
    )[0]["fp"]
        .clone();
    let billing_binding =
        grafr_core::iri::semantic_binding_iri(charge_iri, "urn:grafr:concept:billing");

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
                    <urn:grafr:concept:billing> a skos:Concept ;
                        skos:prefLabel "Billing" ;
                        gr:curationState "curated" .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{}> a gr:SemanticBinding ;
                        gr:subjectEntity <{charge_iri}> ;
                        gr:boundConcept <urn:grafr:concept:billing> ;
                        gr:interfaceFingerprint "{charge_fp}" ;
                        gr:curationState "curated" ;
                        gr:driftState "verified" .
                    <{charge_iri}> gr:implementsConcept <urn:grafr:concept:billing> .
                }}
            }}
            "#,
            billing_binding.as_str()
        ),
    ])
    .assert_success();
    repo.git_commit_all("feat: baseline billing module and curated binding on main");

    // 1. Switch to `feat/catalog` and create a new source file WITHOUT invoking `grafr index`.
    repo.git(&["switch", "-c", "feat/catalog"]).assert_success();
    repo.write_file(
        "catalog/items.rs",
        r#"pub fn fetch_item(sku: &str) -> bool {
    !sku.trim().is_empty()
}
"#,
    );

    let fetch_iri = "urn:grafr:entity:catalog/items.rs#fetch_item";
    assert!(
        wait_until(
            Duration::from_secs(4),
            Box::new(|| {
                let ask = repo
                    .run_grafr(&[
                        "query",
                        "--json",
                        &format!(
                            "ASK {{ GRAPH <urn:grafr:graph:actual> {{ <{fetch_iri}> ?p ?o }} }}"
                        ),
                    ])
                    .stdout_json();
                ask["boolean"] == true
            })
        ),
        "live daemon watcher must automatically index newly created source files without manual `grafr index`"
    );

    let fetch_fp = sparql_rows(
        repo,
        &format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?fp WHERE {{ GRAPH <urn:grafr:graph:actual> {{ <{fetch_iri}> gr:interfaceFingerprint ?fp }} }}"
        ),
    )[0]["fp"]
        .clone();
    let catalog_binding =
        grafr_core::iri::semantic_binding_iri(fetch_iri, "urn:grafr:concept:catalog");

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
                    <urn:grafr:concept:catalog> a skos:Concept ;
                        skos:prefLabel "Catalog" ;
                        gr:curationState "curated" .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{}> a gr:SemanticBinding ;
                        gr:subjectEntity <{fetch_iri}> ;
                        gr:boundConcept <urn:grafr:concept:catalog> ;
                        gr:interfaceFingerprint "{fetch_fp}" ;
                        gr:curationState "curated" ;
                        gr:driftState "verified" .
                    <{fetch_iri}> gr:implementsConcept <urn:grafr:concept:catalog> .
                }}
            }}
            "#,
            catalog_binding.as_str()
        ),
    ])
    .assert_success();

    // 2. Edit `catalog/items.rs` public signature on disk and observe `.grafr/semantic/catalog.trig`
    // transition to `"drifted"` on disk WITHOUT invoking ANY `grafr` CLI command!
    repo.write_file(
        "catalog/items.rs",
        r#"pub fn fetch_item(sku: &str, include_archived: bool) -> bool {
    let _ = include_archived;
    !sku.trim().is_empty()
}
"#,
    );
    let catalog_trig_path = repo.grafr_dir().join("semantic/catalog.trig");
    assert!(
        wait_until(
            Duration::from_secs(4),
            Box::new(|| {
                std::fs::read_to_string(&catalog_trig_path)
                    .map(|s| s.contains("\"drifted\""))
                    .unwrap_or(false)
            })
        ),
        "live watcher must automatically flag Semantic Drift in .grafr/semantic/catalog.trig on signature edit"
    );

    // 3. Move/rename `catalog/items.rs` -> `inventory/items.rs` on disk and observe automatic
    // shard relocation to `.grafr/semantic/inventory.trig` WITHOUT invoking ANY `grafr` CLI command!
    std::fs::create_dir_all(repo.path().join("inventory")).expect("create inventory dir");
    std::fs::rename(
        repo.path().join("catalog/items.rs"),
        repo.path().join("inventory/items.rs"),
    )
    .expect("rename catalog/items.rs -> inventory/items.rs");
    let _ = std::fs::remove_dir(repo.path().join("catalog"));

    let inventory_trig_path = repo.grafr_dir().join("semantic/inventory.trig");
    assert!(
        wait_until(
            Duration::from_secs(4),
            Box::new(|| inventory_trig_path.is_file() && !catalog_trig_path.exists())
        ),
        "live watcher must automatically relocate Semantic Binding from catalog.trig to inventory.trig"
    );
    let inv_trig_contents = repo.read_file(".grafr/semantic/inventory.trig");
    assert!(inv_trig_contents.contains("urn:grafr:entity:inventory/items.rs#fetch_item"));

    repo.git_commit_all("feat: catalog relocated to inventory on feat/catalog");

    // 4. Switch back to `main` (`git switch main`) while the exact same daemon PID is running ->
    // daemon must automatically reload canonical `.grafr/*.ttl` & `.trig` AND re-index `graph:actual`
    // so zero branch split-brain remains!
    repo.git(&["switch", "main"]).assert_success();
    assert!(
        wait_until(
            Duration::from_secs(4),
            Box::new(|| {
                let ask_cat = repo
                    .run_grafr(&[
                        "query",
                        "--json",
                        "ASK { { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:catalog> ?p ?o } } UNION { GRAPH <urn:grafr:graph:semantic> { ?s <https://grafr.dev/ontology/core#boundConcept> <urn:grafr:concept:catalog> } } UNION { GRAPH <urn:grafr:graph:actual> { <urn:grafr:entity:inventory/items.rs#fetch_item> ?ap ?ao } } }",
                    ])
                    .stdout_json();
                ask_cat["boolean"] == false
            })
        ),
        "branch switch to `main` must automatically purge `feat/catalog` vocabulary, semantic bindings, and actual entities from .grafr/db/"
    );

    let main_billing_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            &format!(
                "ASK {{ GRAPH <urn:grafr:graph:semantic> {{ ?b <https://grafr.dev/ontology/core#subjectEntity> <{charge_iri}> }} }}"
            ),
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(main_billing_ask["boolean"], true);

    // 5. Merge `feat/catalog` into `main` -> live watcher reloads merged RDF + source files into the same daemon PID.
    repo.git(&["merge", "--no-edit", "feat/catalog"])
        .assert_success();
    assert!(
        wait_until(
            Duration::from_secs(4),
            Box::new(|| {
                let ask_merged = repo
                    .run_grafr(&[
                        "query",
                        "--json",
                        "ASK { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:billing> ?p1 ?o1 . <urn:grafr:concept:catalog> ?p2 ?o2 . } GRAPH <urn:grafr:graph:semantic> { ?b <https://grafr.dev/ontology/core#subjectEntity> <urn:grafr:entity:inventory/items.rs#fetch_item> . } }",
                    ])
                    .stdout_json();
                ask_merged["boolean"] == true
            })
        ),
        "git merge must automatically reload merged canonical RDF graphs and newly merged source entities"
    );

    let post_status = repo
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        post_status["pid"].as_u64().expect("pid") as u32,
        daemon_pid,
        "all live file watching, branch-switch reloads, and merge reloads must run inside the same background daemon"
    );

    // 6. Active watcher alone must NOT prevent automatic daemon idle shutdown when `idle_timeout` elapses.
    let wt_idle = ws
        .add_worktree("watcher-idle")
        .with_env("GRAFR_DAEMON_IDLE_TIMEOUT_MS", "250");
    wt_idle.run_grafr(&["init"]).assert_success();
    let idle_pid = wt_idle
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json()["pid"]
        .as_u64()
        .expect("idle pid") as u32;
    assert!(
        wait_until(
            Duration::from_secs(3),
            Box::new(|| !grafr_test_support::is_grafr_process_alive(idle_pid))
        ),
        "active notify watcher must NOT prevent daemon idle shutdown when no IPC or web client is active"
    );
}

#[test]
fn enrich_dry_run_estimates_tokens_and_cost_offline_and_enforces_secret_hygiene() {
    use grafr_core::adapters::{GRAFR_KEYRING_SERVICE, SecretStore};
    use grafr_test_support::InMemorySecretStore;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "src/orders.rs",
        r#"pub fn create_order(customer_id: &str, total_cents: i64) -> bool {
    !customer_id.is_empty() && total_cents > 0
}

pub fn cancel_order(order_id: &str) -> bool {
    !order_id.is_empty()
}
"#,
    );
    repo.run_grafr(&["init"]).assert_success();
    let clean_config = repo.read_file(".grafr/config.toml");

    // 1. Embedded secret keys and URL userinfo credentials in `.grafr/config.toml` must be rejected.
    repo.write_file(
        ".grafr/config.toml",
        "[enrichment]\nprovider = \"openai\"\nmodel = \"gpt-4o-mini\"\napi_key = \"sk-embedded-forbidden\"\n",
    );
    let bad_cfg_out = repo.run_grafr(&["enrich", "--dry-run"]);
    bad_cfg_out.assert_failure();
    assert!(
        bad_cfg_out.stderr.contains("forbidden") || bad_cfg_out.stderr.contains("api_key"),
        "expected embedded secret error, got: {}",
        bad_cfg_out.stderr
    );

    repo.write_file(
        ".grafr/config.toml",
        "[enrichment]\nprovider = \"openai\"\nmodel = \"gpt-4o-mini\"\nendpoint = \"https://user:sk-secret@api.openai.com\"\n",
    );
    repo.run_grafr(&["enrich", "--dry-run"]).assert_failure();

    // Restore clean `.grafr/config.toml`.
    repo.write_file(".grafr/config.toml", clean_config);

    // 2. `grafr enrich --dry-run --json` estimates tokens & USD cost upfront with zero network calls
    // and without requiring external BYOK API keys to be exported yet.
    let openai_dry = repo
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
    assert_eq!(openai_dry["dry_run"], true);
    assert_eq!(openai_dry["provider"], "openai");
    assert_eq!(openai_dry["model"], "gpt-4o-mini");
    let entities_count = openai_dry["entities_count"]
        .as_u64()
        .expect("entities_count");
    assert!(
        entities_count >= 2,
        "expected indexed entities in estimate, got {entities_count}"
    );
    let in_tok = openai_dry["usage"]["input_tokens"]
        .as_u64()
        .expect("input_tokens");
    let out_tok = openai_dry["usage"]["output_tokens"]
        .as_u64()
        .expect("output_tokens");
    let total_tok = openai_dry["usage"]["total_tokens"]
        .as_u64()
        .expect("total_tokens");
    assert!(in_tok > 0 && out_tok > 0);
    assert_eq!(total_tok, in_tok + out_tok);
    let cost_usd = openai_dry["estimated_cost_usd"]
        .as_f64()
        .expect("estimated_cost_usd");
    assert!(
        cost_usd > 0.0,
        "BYOK external provider dry-run must report positive estimated USD cost, got {cost_usd}"
    );

    // Local Ollama dry-run reports zero USD cost and zero required credentials.
    let ollama_dry = repo
        .run_grafr(&["enrich", "--provider", "ollama", "--dry-run", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(ollama_dry["dry_run"], true);
    assert_eq!(ollama_dry["provider"], "ollama");
    assert_eq!(
        ollama_dry["estimated_cost_usd"]
            .as_f64()
            .expect("ollama cost"),
        0.0
    );

    // 3. Live `grafr enrich` for BYOK providers without credentials fails cleanly before network I/O.
    let missing_cred = repo.run_grafr_with_env(
        &[
            "enrich",
            "--provider",
            "openai",
            "--endpoint",
            "http://127.0.0.1:9",
        ],
        &[("OPENAI_API_KEY", "")],
    );
    missing_cred.assert_failure();
    assert!(
        missing_cred
            .stderr
            .to_ascii_lowercase()
            .contains("credential")
            || missing_cred.stderr.contains("OPENAI_API_KEY"),
        "expected missing credential error, got: {}",
        missing_cred.stderr
    );

    // 4. Verify `EnvAndKeyringSecretStore` precedence (environment variable -> SecretStore keyring fallback -> zero-cred Ollama).
    let keyring_fake = InMemorySecretStore::new()
        .with_secret(GRAFR_KEYRING_SERVICE, "anthropic", "keyring-ant-secret")
        .with_secret(GRAFR_KEYRING_SERVICE, "gemini", "keyring-gem-secret");
    let store =
        grafr_semantic::secrets::EnvAndKeyringSecretStore::with_env_lookup(keyring_fake, |key| {
            match key {
                "ANTHROPIC_API_KEY" => Some("env-ant-override".to_string()),
                _ => None,
            }
        });
    assert_eq!(
        store
            .get_secret(GRAFR_KEYRING_SERVICE, "anthropic")
            .unwrap(),
        Some("env-ant-override".to_string())
    );
    assert_eq!(
        store.get_secret(GRAFR_KEYRING_SERVICE, "gemini").unwrap(),
        Some("keyring-gem-secret".to_string())
    );
    assert_eq!(
        store.get_secret(GRAFR_KEYRING_SERVICE, "openai").unwrap(),
        None
    );
    assert_eq!(
        store.get_secret(GRAFR_KEYRING_SERVICE, "ollama").unwrap(),
        None
    );
}

#[test]
fn live_enrichment_injects_vocabulary_validates_schema_emits_prov_metadata_and_protects_curated_records()
 {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "src/billing/checkout.rs",
        r#"pub fn charge(amount_cents: i64) -> bool {
    amount_cents > 0
}

pub fn refund(amount_cents: i64) -> bool {
    amount_cents > 0
}
"#,
    );
    repo.write_file(
        "src/shipping/dispatch.rs",
        r#"pub fn ship_order(order_id: &str) -> bool {
    !order_id.is_empty()
}
"#,
    );

    repo.run_grafr(&["init"]).assert_success();
    let ontology_before = repo.read_file(".grafr/ontology.ttl");

    let charge_iri = "urn:grafr:entity:src/billing/checkout.rs#charge";
    let refund_iri = "urn:grafr:entity:src/billing/checkout.rs#refund";
    let ship_iri = "urn:grafr:entity:src/shipping/dispatch.rs#ship_order";

    let charge_fp = sparql_rows(
        repo,
        &format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?fp WHERE {{ GRAPH <urn:grafr:graph:actual> {{ <{charge_iri}> gr:interfaceFingerprint ?fp }} }}"
        ),
    )[0]["fp"]
        .clone();
    let charge_binding =
        grafr_core::iri::semantic_binding_iri(charge_iri, "urn:grafr:concept:billing");

    // Seed a Curated DomainConcept (`Billing`) and a Curated SemanticBinding on `charge`.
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
                    <urn:grafr:concept:billing> a skos:Concept ;
                        skos:prefLabel "Billing" ;
                        skos:definition "Human-ratified billing capability" ;
                        gr:curationState "curated" .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{}> a gr:SemanticBinding ;
                        gr:subjectEntity <{charge_iri}> ;
                        gr:boundConcept <urn:grafr:concept:billing> ;
                        gr:interfaceFingerprint "{charge_fp}" ;
                        gr:curationState "curated" ;
                        gr:driftState "verified" .
                    <{charge_iri}> gr:implementsConcept <urn:grafr:concept:billing> .
                }}
            }}
            "#,
            charge_binding.as_str()
        ),
    ])
    .assert_success();

    // Spin up a deterministic local HTTP mock server testing Ollama, OpenAI, Anthropic, Gemini, and invalid output!
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock LLM server");
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");

    #[derive(Clone)]
    struct CapturedReq {
        path: String,
        headers_lower: String,
        body: String,
    }
    let captured: Arc<Mutex<Vec<CapturedReq>>> = Arc::new(Mutex::new(Vec::new()));
    let next_payload: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));

    let captured_srv = Arc::clone(&captured);
    let payload_srv = Arc::clone(&next_payload);
    let server_handle = thread::spawn(move || {
        for _ in 0..5 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                if header_end.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let hend = pos + 4;
                    header_end = Some(hend);
                    let hdr_str = String::from_utf8_lossy(&raw[..hend]);
                    for line in hdr_str.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(hend) = header_end
                    && raw.len() >= hend + content_len
                {
                    break;
                }
            }
            let hend = header_end.unwrap_or(raw.len());
            let hdr_text = String::from_utf8_lossy(&raw[..hend]).to_string();
            let first_line = hdr_text.lines().next().unwrap_or("");
            let path = first_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .to_string();
            let body_text = String::from_utf8_lossy(&raw[hend..]).to_string();
            captured_srv.lock().unwrap().push(CapturedReq {
                path: path.clone(),
                headers_lower: hdr_text.to_ascii_lowercase(),
                body: body_text,
            });

            let structured_json = payload_srv.lock().unwrap().clone();
            let resp_body = if path.starts_with("/api/chat") {
                serde_json::json!({
                    "message": { "role": "assistant", "content": structured_json },
                    "prompt_eval_count": 140,
                    "eval_count": 65
                })
                .to_string()
            } else if path.starts_with("/v1/chat/completions") {
                serde_json::json!({
                    "choices": [{ "message": { "content": structured_json } }],
                    "usage": { "prompt_tokens": 150, "completion_tokens": 70 }
                })
                .to_string()
            } else if path.starts_with("/v1/messages") {
                let parsed_val: serde_json::Value =
                    serde_json::from_str(&structured_json).unwrap_or(serde_json::json!({}));
                serde_json::json!({
                    "content": [{ "type": "tool_use", "name": "emit_enrichment", "input": parsed_val }],
                    "usage": { "input_tokens": 160, "output_tokens": 75 }
                })
                .to_string()
            } else {
                serde_json::json!({
                    "candidates": [{ "content": { "parts": [{ "text": structured_json }] } }],
                    "usageMetadata": { "promptTokenCount": 145, "candidatesTokenCount": 68 }
                })
                .to_string()
            };

            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(http_resp.as_bytes());
            let _ = stream.flush();
        }
    });

    // 1. Run zero-credential local `ollama` enrichment that:
    // - reuses existing `billing` concept for `refund`,
    // - proposes new `order-fulfillment` concept for `ship_order`, AND
    // - attempts to overwrite curated `billing` definition & curated `charge` binding!
    *next_payload.lock().unwrap() = serde_json::json!({
        "proposed_concepts": [
            {
                "slug": "billing",
                "pref_label": "Mutated Billing Label",
                "alt_labels": [],
                "broader_slugs": [],
                "definition": "LLM attempted to overwrite human-curated concept"
            },
            {
                "slug": "order-fulfillment",
                "pref_label": "Order Fulfillment",
                "alt_labels": ["Shipping"],
                "broader_slugs": [],
                "definition": "Coordinates order dispatch and shipment."
            }
        ],
        "proposed_bindings": [
            {
                "subject_entity_iri": charge_iri,
                "concept_slug": "order-fulfillment",
                "rationale": "LLM attempted to overwrite curated charge binding"
            },
            {
                "subject_entity_iri": refund_iri,
                "concept_slug": "billing",
                "rationale": "Processes customer refunds under Billing."
            },
            {
                "subject_entity_iri": ship_iri,
                "concept_slug": "order-fulfillment",
                "rationale": "Dispatches paid orders."
            }
        ]
    })
    .to_string();

    let ollama_res = repo
        .run_grafr(&[
            "enrich",
            "--provider",
            "ollama",
            "--model",
            "qwen2.5-coder:7b",
            "--endpoint",
            &base_url,
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(ollama_res["dry_run"], false);

    // Verify existing `vocabulary.ttl` (`Billing`) was injected into the Ollama prompt!
    {
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].path, "/api/chat");
        assert!(
            reqs[0].body.contains("Human-ratified billing capability")
                && reqs[0].body.contains("urn:grafr:concept:billing"),
            "existing vocabulary.ttl DomainConcept must be injected into LLM prompt"
        );
    }

    // Closed `ontology.ttl` must NEVER be mutated!
    assert_eq!(repo.read_file(".grafr/ontology.ttl"), ontology_before);
    assert_no_blank_nodes_in_turtle("vocabulary.ttl", &repo.read_file(".grafr/vocabulary.ttl"));
    assert_no_blank_nodes_in_trig(
        "semantic/src.trig",
        &repo.read_file(".grafr/semantic/src.trig"),
    );

    // Verify Curated `billing` concept was strictly protected from overwrite!
    let billing_concept_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        SELECT ?label ?def ?state WHERE {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:billing> skos:prefLabel ?label ;
                    skos:definition ?def ;
                    gr:curationState ?state .
            }
        }
        "#,
    );
    assert_eq!(billing_concept_rows.len(), 1);
    assert_eq!(billing_concept_rows[0]["label"], "Billing");
    assert_eq!(
        billing_concept_rows[0]["def"],
        "Human-ratified billing capability"
    );
    assert_eq!(billing_concept_rows[0]["state"], "curated");

    // Verify Curated `charge` binding was strictly protected (still curated & bound only to `billing`)!
    let charge_bindings = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?concept ?state WHERE {{
                GRAPH <urn:grafr:graph:semantic> {{
                    ?b a gr:SemanticBinding ;
                        gr:subjectEntity <{charge_iri}> ;
                        gr:boundConcept ?concept ;
                        gr:curationState ?state .
                }}
            }}
            "#
        ),
    );
    assert_eq!(charge_bindings.len(), 1);
    assert_eq!(charge_bindings[0]["concept"], "urn:grafr:concept:billing");
    assert_eq!(charge_bindings[0]["state"], "curated");

    // Verify newly induced `order-fulfillment` concept & `ship_order` / `refund` bindings entered
    // strictly as `"inferred"` with W3C PROV-O metadata (`prov:wasAttributedTo` + `prov:generatedAtTime`).
    let ship_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            PREFIX prov: <http://www.w3.org/ns/prov#>
            SELECT ?conceptState ?conceptAttr ?conceptTime ?bindState ?drift ?bindAttr ?bindTime WHERE {{
                GRAPH <urn:grafr:graph:vocabulary> {{
                    <urn:grafr:concept:order-fulfillment> gr:curationState ?conceptState ;
                        prov:wasAttributedTo ?conceptAttr ;
                        prov:generatedAtTime ?conceptTime .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    ?b a gr:SemanticBinding ;
                        gr:subjectEntity <{ship_iri}> ;
                        gr:boundConcept <urn:grafr:concept:order-fulfillment> ;
                        gr:curationState ?bindState ;
                        gr:driftState ?drift ;
                        prov:wasAttributedTo ?bindAttr ;
                        prov:generatedAtTime ?bindTime .
                    <{ship_iri}> gr:implementsConcept <urn:grafr:concept:order-fulfillment> .
                }}
            }}
            "#
        ),
    );
    assert_eq!(ship_rows.len(), 1);
    assert_eq!(ship_rows[0]["conceptState"], "inferred");
    assert!(ship_rows[0]["conceptAttr"].contains("ollama"));
    assert!(ship_rows[0]["conceptTime"].ends_with('Z'));
    assert_eq!(ship_rows[0]["bindState"], "inferred");
    assert_eq!(ship_rows[0]["drift"], "verified");
    assert!(ship_rows[0]["bindAttr"].contains("ollama"));
    assert!(ship_rows[0]["bindTime"].ends_with('Z'));

    // 2. Exercise authenticated BYOK `openai`, `anthropic`, and `gemini` HTTP adapters scoped to `src/shipping`.
    *next_payload.lock().unwrap() = serde_json::json!({
        "proposed_concepts": [],
        "proposed_bindings": [
            {
                "subject_entity_iri": ship_iri,
                "concept_slug": "order-fulfillment",
                "rationale": "Re-verified by BYOK provider"
            }
        ]
    })
    .to_string();

    repo.run_grafr_with_env(
        &[
            "enrich",
            "--provider",
            "openai",
            "--model",
            "gpt-4o-mini",
            "--endpoint",
            &base_url,
            "--module",
            "src/shipping",
            "--yes",
            "--json",
        ],
        &[("OPENAI_API_KEY", "sk-openai-test-key")],
    )
    .assert_success();

    repo.run_grafr_with_env(
        &[
            "enrich",
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-4-5",
            "--endpoint",
            &base_url,
            "--module",
            "src/shipping",
            "--yes",
            "--json",
        ],
        &[("ANTHROPIC_API_KEY", "sk-ant-test-key")],
    )
    .assert_success();

    repo.run_grafr_with_env(
        &[
            "enrich",
            "--provider",
            "gemini",
            "--model",
            "gemini-2.5-flash",
            "--endpoint",
            &base_url,
            "--module",
            "src/shipping",
            "--yes",
            "--json",
        ],
        &[("GEMINI_API_KEY", "gem-test-key")],
    )
    .assert_success();

    {
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[1].path, "/v1/chat/completions");
        assert!(
            reqs[1]
                .headers_lower
                .contains("authorization: bearer sk-openai-test-key")
        );
        assert_eq!(reqs[2].path, "/v1/messages");
        assert!(reqs[2].headers_lower.contains("x-api-key: sk-ant-test-key"));
        assert!(reqs[3].path.contains("gemini-2.5-flash:generateContent"));
        assert!(
            reqs[3]
                .headers_lower
                .contains("x-goog-api-key: gem-test-key")
        );
    }

    // 3. Invalid structured output referencing a hallucinated `subject_entity_iri` must be rejected
    // without mutating `.grafr/vocabulary.ttl` or `.grafr/semantic/*.trig`.
    let vocab_before_invalid = repo.read_file(".grafr/vocabulary.ttl");
    let sem_before_invalid = repo.read_file(".grafr/semantic/src.trig");
    *next_payload.lock().unwrap() = serde_json::json!({
        "proposed_concepts": [],
        "proposed_bindings": [
            {
                "subject_entity_iri": "urn:grafr:entity:src/ghost.rs#hallucinated",
                "concept_slug": "order-fulfillment"
            }
        ]
    })
    .to_string();

    repo.run_grafr(&["enrich", "--provider", "ollama", "--endpoint", &base_url])
        .assert_failure();

    assert_eq!(
        repo.read_file(".grafr/vocabulary.ttl"),
        vocab_before_invalid
    );
    assert_eq!(
        repo.read_file(".grafr/semantic/src.trig"),
        sem_before_invalid
    );
    assert_eq!(repo.read_file(".grafr/ontology.ttl"), ontology_before);

    let _ = server_handle.join();
}

#[test]
fn curate_promotes_inferred_and_drifted_records_rejects_noisy_suggestions_protecting_curated_and_merges_duplicate_concepts()
 {
    use grafr_core::adapters::{DomainConceptProposal, SemanticBindingProposal};
    use grafr_core::daemon::client::DaemonClient;
    use grafr_semantic::backend::{SemanticBackend, provenance_agent_iri};
    use grafr_semantic::enrich::propose_inferred_semantic_bindings;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "curate-svc"
version = "0.1.0"
edition = "2024"
"#,
    );
    repo.write_file(
        "src/api/payments.rs",
        r#"#[post("/api/payments")]
pub fn post_payment(amount_cents: i64) -> bool {
    amount_cents > 0
}
"#,
    );
    repo.write_file(
        "src/billing/refunds.rs",
        r#"pub fn issue_refund(amount_cents: i64) -> bool {
    amount_cents > 0
}
"#,
    );
    repo.write_file(
        "src/util/noise.rs",
        r#"pub fn format_log(msg: &str) -> usize {
    msg.len()
}
"#,
    );

    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&["shapes", "add-template", "require-endpoint-concept"])
        .assert_success();
    repo.git_commit_all("chore: baseline repo with public endpoint SHACL invariant");

    let endpoint_iri = "urn:grafr:entity:src/api/payments.rs#post_payment";
    let refund_iri = "urn:grafr:entity:src/billing/refunds.rs#issue_refund";
    let noise_iri = "urn:grafr:entity:src/util/noise.rs#format_log";

    // Seed three `inferred` DomainConcepts (`payments`, duplicate `payment-processing`, and `noisy-logging`)
    // plus `inferred` SemanticBindings via the public `propose_inferred_semantic_bindings` seam.
    let client = DaemonClient::for_worktree(repo.path());
    let backend = SemanticBackend::Daemon {
        client: &client,
        daemon_exe: ws.grafr_bin(),
    };
    let agent = provenance_agent_iri("ollama", "qwen2.5-coder:7b");
    propose_inferred_semantic_bindings(
        repo.path(),
        &backend,
        &[
            DomainConceptProposal {
                slug: "payments".to_string(),
                pref_label: "Payments".to_string(),
                alt_labels: vec!["Checkout".to_string()],
                broader_slugs: vec![],
                definition: Some("Customer payment capture.".to_string()),
            },
            DomainConceptProposal {
                slug: "payment-processing".to_string(),
                pref_label: "Payment Processing".to_string(),
                alt_labels: vec!["Card Settlement".to_string()],
                broader_slugs: vec![],
                definition: Some("Duplicate synonym for payment workflows.".to_string()),
            },
            DomainConceptProposal {
                slug: "noisy-logging".to_string(),
                pref_label: "Noisy Logging".to_string(),
                alt_labels: vec![],
                broader_slugs: vec![],
                definition: None,
            },
        ],
        &[
            SemanticBindingProposal {
                subject_entity_iri: endpoint_iri.to_string(),
                concept_slug: "payments".to_string(),
                rationale: Some("HTTP payment capture endpoint.".to_string()),
            },
            SemanticBindingProposal {
                subject_entity_iri: refund_iri.to_string(),
                concept_slug: "payment-processing".to_string(),
                rationale: Some("Refund workflow.".to_string()),
            },
            SemanticBindingProposal {
                subject_entity_iri: noise_iri.to_string(),
                concept_slug: "noisy-logging".to_string(),
                rationale: None,
            },
        ],
        &agent,
    )
    .expect("seed inferred proposals");

    // While `post_payment`'s binding & concept are still `inferred`, SHACL `require-endpoint-concept` MUST fail!
    repo.run_grafr(&["verify", "--allow-governance-edits"])
        .assert_failure();

    // 1. `grafr curate promote` promotes `post_payment`'s binding (and its bound `payments` concept)
    // from `inferred` -> `curated`, satisfying the SHACL gate!
    let ep_binding =
        grafr_core::iri::semantic_binding_iri(endpoint_iri, "urn:grafr:concept:payments");
    let promote_out = repo
        .run_grafr(&["curate", "promote", ep_binding.as_str(), "--json"])
        .assert_success()
        .stdout_json();
    assert!(
        promote_out["promoted_bindings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(ep_binding.as_str()))
    );

    repo.run_grafr(&["verify", "--allow-governance-edits"])
        .assert_success();

    // 2. Modify `post_payment`'s public signature so its curated binding flags `driftState "drifted"`,
    // then run `grafr curate promote` to re-ratify it -> refreshes `gr:interfaceFingerprint` to current
    // fingerprint and restores `gr:driftState "verified"`!
    repo.write_file(
        "src/api/payments.rs",
        r#"#[post("/api/payments")]
pub fn post_payment(amount_cents: i64, idempotency_key: &str) -> bool {
    !idempotency_key.is_empty() && amount_cents > 0
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();
    let drifted_check = sparql_rows(
        repo,
        &format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?d WHERE {{ GRAPH <urn:grafr:graph:semantic> {{ <{}> gr:driftState ?d }} }}",
            ep_binding.as_str()
        ),
    );
    assert_eq!(drifted_check[0]["d"], "drifted");

    repo.run_grafr(&["curate", "promote", endpoint_iri, "--json"])
        .assert_success();

    let reverified = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?actualFp ?boundFp ?drift ?state WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{endpoint_iri}> gr:interfaceFingerprint ?actualFp .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{}> gr:interfaceFingerprint ?boundFp ;
                        gr:driftState ?drift ;
                        gr:curationState ?state .
                }}
            }}
            "#,
            ep_binding.as_str()
        ),
    );
    assert_eq!(reverified.len(), 1);
    assert_eq!(reverified[0]["boundFp"], reverified[0]["actualFp"]);
    assert_eq!(reverified[0]["drift"], "verified");
    assert_eq!(reverified[0]["state"], "curated");

    // 3. `grafr curate reject` removes noisy `inferred` concepts/bindings, but REFUSES to delete
    // `curated` concepts or bindings unless `--force` is explicitly supplied!
    repo.run_grafr(&["curate", "reject", "noisy-logging", "--json"])
        .assert_success();
    let noise_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            "ASK { { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:noisy-logging> ?p ?o } } UNION { GRAPH <urn:grafr:graph:semantic> { ?b <https://grafr.dev/ontology/core#boundConcept> <urn:grafr:concept:noisy-logging> } } }",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(noise_ask["boolean"], false);

    // Refuses to reject `curated` binding or `curated` concept without `--force`.
    repo.run_grafr(&["curate", "reject", ep_binding.as_str()])
        .assert_failure();
    repo.run_grafr(&["curate", "reject", "payments"])
        .assert_failure();

    // 4. `grafr curate merge` merges duplicate `payment-processing` into `payments`, preserving
    // `skos:altLabel` synonyms ("Payment Processing", "Card Settlement") and rewriting
    // `gr:boundConcept` and `gr:implementsConcept` across `.grafr/vocabulary.ttl` and `.grafr/semantic/*.trig`!
    repo.run_grafr(&[
        "curate",
        "merge",
        "payment-processing",
        "payments",
        "--json",
    ])
    .assert_success();

    assert_no_blank_nodes_in_turtle("vocabulary.ttl", &repo.read_file(".grafr/vocabulary.ttl"));
    assert_no_blank_nodes_in_trig(
        "semantic/src.trig",
        &repo.read_file(".grafr/semantic/src.trig"),
    );

    let old_dup_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            "ASK { { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:payment-processing> ?p ?o } } UNION { GRAPH <urn:grafr:graph:semantic> { ?s ?sp <urn:grafr:concept:payment-processing> } } }",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(
        old_dup_ask["boolean"], false,
        "merged source DomainConcept must be completely removed from vocabulary and semantic graphs"
    );

    let alt_rows = sparql_rows(
        repo,
        r#"
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        SELECT ?alt WHERE {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> skos:altLabel ?alt .
            }
        }
        ORDER BY ?alt
        "#,
    );
    let alts: Vec<&str> = alt_rows.iter().map(|r| r["alt"].as_str()).collect();
    assert!(alts.contains(&"Checkout"));
    assert!(alts.contains(&"Payment Processing"));
    assert!(alts.contains(&"Card Settlement"));

    let expected_refund_binding =
        grafr_core::iri::semantic_binding_iri(refund_iri, "urn:grafr:concept:payments");
    let refund_merged_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?b WHERE {{
                GRAPH <urn:grafr:graph:semantic> {{
                    ?b a gr:SemanticBinding ;
                        gr:subjectEntity <{refund_iri}> ;
                        gr:boundConcept <urn:grafr:concept:payments> .
                    <{refund_iri}> gr:implementsConcept <urn:grafr:concept:payments> .
                }}
            }}
            "#
        ),
    );
    assert_eq!(refund_merged_rows.len(), 1);
    assert_eq!(refund_merged_rows[0]["b"], expected_refund_binding.as_str());

    // Finally verify `--force` allows explicitly deleting a curated concept when requested by a human.
    repo.run_grafr(&["curate", "promote", expected_refund_binding.as_str()])
        .assert_success();
    repo.run_grafr(&[
        "curate",
        "reject",
        "--force",
        expected_refund_binding.as_str(),
    ])
    .assert_success();
    let forced_gone_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            &format!(
                "ASK {{ GRAPH <urn:grafr:graph:semantic> {{ <{}> ?p ?o }} }}",
                expected_refund_binding.as_str()
            ),
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(forced_gone_ask["boolean"], false);
}

#[test]
fn drifted_only_enrichment_bulk_curation_and_injected_adapter_seams_work_end_to_end() {
    use grafr_core::daemon::client::DaemonClient;
    use grafr_semantic::backend::SemanticBackend;
    use grafr_semantic::enrich::{EnrichOptions, run_enrichment};
    use grafr_test_support::{FakeLlmProvider, InMemorySecretStore};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "src/accounts/auth.rs",
        r#"pub fn verify_token(token: &str) -> bool {
    !token.is_empty()
}
"#,
    );
    repo.write_file(
        "src/catalog/search.rs",
        r#"pub fn search_products(query: &str) -> usize {
    query.len()
}
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    let client = DaemonClient::for_worktree(repo.path());
    let backend = SemanticBackend::Daemon {
        client: &client,
        daemon_exe: ws.grafr_bin(),
    };
    let fake_llm = FakeLlmProvider::default();
    let secrets = InMemorySecretStore::new();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    // 1. Run enrichment via injected `FakeLlmProvider` + `InMemorySecretStore` seam -> induces `accounts` and `catalog`.
    let report = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions::default(),
            &secrets,
            Some(&fake_llm),
        ))
        .expect("enrichment via FakeLlmProvider");
    assert_eq!(report.entities_count, 2);
    assert_eq!(report.proposed_concepts_written, 2);
    assert_eq!(report.proposed_bindings_written, 2);

    // Promote ONLY `accounts` + `verify_token` to `curated`, leaving `catalog` + `search_products` as `inferred`.
    repo.run_grafr(&[
        "curate",
        "promote",
        "urn:grafr:entity:src/accounts/auth.rs#verify_token",
    ])
    .assert_success();

    // `grafr curate reject --all-inferred` removes only `inferred` records (`catalog`), keeping `curated` (`accounts`) intact.
    let reject_bulk = repo
        .run_grafr(&["curate", "reject", "--all-inferred", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        reject_bulk["rejected_concepts"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        reject_bulk["rejected_bindings"].as_array().unwrap().len(),
        1
    );

    let surviving_concepts = sparql_rows(
        repo,
        "PREFIX skos: <http://www.w3.org/2004/02/skos/core#> SELECT ?c WHERE { GRAPH <urn:grafr:graph:vocabulary> { ?c a skos:Concept } }",
    );
    assert_eq!(surviving_concepts.len(), 1);
    assert_eq!(surviving_concepts[0]["c"], "urn:grafr:concept:accounts");

    // 2. Cause Semantic Drift on `verify_token`, while `search_products` is not drifted ->
    // `grafr enrich --drifted-only --dry-run --json` selects strictly the 1 drifted entity!
    repo.write_file(
        "src/accounts/auth.rs",
        r#"pub fn verify_token(token: &str, audience: &str) -> bool {
    !token.is_empty() && !audience.is_empty()
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();

    let drifted_dry = repo
        .run_grafr(&["enrich", "--drifted-only", "--dry-run", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        drifted_dry["entities_count"].as_u64(),
        Some(1),
        "--drifted-only must scope strictly to entities with drifted Semantic Bindings"
    );

    // `grafr curate promote --all` re-verifies drifted bindings cleanly.
    repo.run_grafr(&["curate", "promote", "--all"])
        .assert_success();
    let post_drifted_dry = repo
        .run_grafr(&["enrich", "--drifted-only", "--dry-run", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(post_drifted_dry["entities_count"].as_u64(), Some(0));
}

#[test]
fn deleted_bound_entity_flags_semantic_binding_as_drifted() {
    use grafr_core::adapters::{DomainConceptProposal, SemanticBindingProposal};
    use grafr_core::daemon::client::DaemonClient;
    use grafr_semantic::backend::{SemanticBackend, provenance_agent_iri};
    use grafr_semantic::enrich::propose_inferred_semantic_bindings;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"drift-delete\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/billing.rs",
        r#"pub fn charge_card(cents: i64) -> bool {
    cents > 0
}

pub fn legacy_refund(cents: i64) -> bool {
    cents > 100
}
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    let charge_iri = "urn:grafr:entity:src/billing.rs#charge_card";
    let refund_iri = "urn:grafr:entity:src/billing.rs#legacy_refund";
    let client = DaemonClient::for_worktree(repo.path());
    let backend = SemanticBackend::Daemon {
        client: &client,
        daemon_exe: ws.grafr_bin(),
    };
    let agent = provenance_agent_iri("ollama", "qwen2.5-coder:7b");
    propose_inferred_semantic_bindings(
        repo.path(),
        &backend,
        &[DomainConceptProposal {
            slug: "billing".to_string(),
            pref_label: "Billing".to_string(),
            alt_labels: vec![],
            broader_slugs: vec![],
            definition: None,
        }],
        &[
            SemanticBindingProposal {
                subject_entity_iri: charge_iri.to_string(),
                concept_slug: "billing".to_string(),
                rationale: None,
            },
            SemanticBindingProposal {
                subject_entity_iri: refund_iri.to_string(),
                concept_slug: "billing".to_string(),
                rationale: None,
            },
        ],
        &agent,
    )
    .expect("seed bindings");

    repo.run_grafr(&["curate", "promote", "--all"])
        .assert_success();

    // Delete `legacy_refund` completely without moving it anywhere.
    repo.write_file(
        "src/billing.rs",
        "pub fn charge_card(cents: i64) -> bool {\n    cents > 0\n}\n",
    );
    let idx_json = repo
        .run_grafr(&["index", "--json"])
        .assert_success()
        .stdout_json();

    let refund_binding =
        grafr_core::iri::semantic_binding_iri(refund_iri, "urn:grafr:concept:billing");
    let charge_binding =
        grafr_core::iri::semantic_binding_iri(charge_iri, "urn:grafr:concept:billing");

    let newly_drifted: Vec<&str> = idx_json["newly_drifted_bindings"]
        .as_array()
        .expect("newly_drifted_bindings array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        newly_drifted.contains(&refund_binding.as_str()),
        "deleted bound entity must be included in newly_drifted_bindings; got={newly_drifted:?}"
    );
    assert!(
        !newly_drifted.contains(&charge_binding.as_str()),
        "surviving unchanged entity must remain verified; got={newly_drifted:?}"
    );

    let drift_rows = sparql_rows(
        repo,
        &format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?d WHERE {{ GRAPH <urn:grafr:graph:semantic> {{ <{}> gr:driftState ?d }} }}",
            refund_binding.as_str()
        ),
    );
    assert_eq!(drift_rows[0]["d"], "drifted");
}

#[test]
fn module_level_curate_promote_and_reject_expand_to_member_entity_bindings() {
    use grafr_core::adapters::{DomainConceptProposal, SemanticBindingProposal};
    use grafr_core::daemon::client::DaemonClient;
    use grafr_semantic::backend::{SemanticBackend, provenance_agent_iri};
    use grafr_semantic::enrich::propose_inferred_semantic_bindings;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "src/payments.rs",
        r#"pub fn authorize(cents: i64) -> bool {
    cents > 0
}

pub fn capture(cents: i64) -> bool {
    cents > 0
}
"#,
    );
    repo.write_file(
        "src/orders.rs",
        "pub fn create_order(id: &str) -> bool {\n    !id.is_empty()\n}\n",
    );

    repo.run_grafr(&["init"]).assert_success();

    let auth_iri = "urn:grafr:entity:src/payments.rs#authorize";
    let cap_iri = "urn:grafr:entity:src/payments.rs#capture";
    let order_iri = "urn:grafr:entity:src/orders.rs#create_order";
    let client = DaemonClient::for_worktree(repo.path());
    let backend = SemanticBackend::Daemon {
        client: &client,
        daemon_exe: ws.grafr_bin(),
    };
    let agent = provenance_agent_iri("ollama", "qwen2.5-coder:7b");
    propose_inferred_semantic_bindings(
        repo.path(),
        &backend,
        &[
            DomainConceptProposal {
                slug: "payments-cap".to_string(),
                pref_label: "Payments".to_string(),
                alt_labels: vec![],
                broader_slugs: vec![],
                definition: None,
            },
            DomainConceptProposal {
                slug: "orders-cap".to_string(),
                pref_label: "Orders".to_string(),
                alt_labels: vec![],
                broader_slugs: vec![],
                definition: None,
            },
        ],
        &[
            SemanticBindingProposal {
                subject_entity_iri: auth_iri.to_string(),
                concept_slug: "payments-cap".to_string(),
                rationale: None,
            },
            SemanticBindingProposal {
                subject_entity_iri: cap_iri.to_string(),
                concept_slug: "payments-cap".to_string(),
                rationale: None,
            },
            SemanticBindingProposal {
                subject_entity_iri: order_iri.to_string(),
                concept_slug: "orders-cap".to_string(),
                rationale: None,
            },
        ],
        &agent,
    )
    .expect("seed inferred bindings");

    // 1. Module-level `curate promote` expands `urn:grafr:entity:src/payments.rs` to both member bindings.
    let promote_res = repo
        .run_grafr(&[
            "curate",
            "promote",
            "urn:grafr:entity:src/payments.rs",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    let promoted_bindings: Vec<&str> = promote_res["promoted_bindings"]
        .as_array()
        .expect("promoted_bindings")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(promoted_bindings.len(), 2);

    // 2. Module-level `curate reject` removes inferred bindings in `src/orders.rs`.
    let reject_orders = repo
        .run_grafr(&[
            "curate",
            "reject",
            "urn:grafr:entity:src/orders.rs",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(
        reject_orders["rejected_bindings"].as_array().unwrap().len(),
        1
    );

    // 3. Module-level `curate reject` refuses curated bindings in `src/payments.rs` without `--force`,
    // and deletes both when `--force` is provided.
    repo.run_grafr(&["curate", "reject", "urn:grafr:entity:src/payments.rs"])
        .assert_failure();
    let forced_reject = repo
        .run_grafr(&[
            "curate",
            "reject",
            "--force",
            "urn:grafr:entity:src/payments.rs",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(
        forced_reject["rejected_bindings"].as_array().unwrap().len(),
        2
    );
}

#[test]
fn paid_byok_cli_enrichment_refuses_non_interactive_without_yes_and_proceeds_with_yes() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "src/orders.rs",
        "pub fn settle_order(id: &str) -> bool {\n    !id.is_empty()\n}\n",
    );
    repo.run_grafr(&["init"]).assert_success();

    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock server");
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");
    let hit_count = Arc::new(Mutex::new(0usize));
    let hit_count_srv = Arc::clone(&hit_count);

    let srv = thread::spawn(move || {
        // Expect exactly 1 request (the `--yes` run; the non-`--yes` run must refuse before HTTP I/O).
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            *hit_count_srv.lock().unwrap() += 1;
            let content = serde_json::json!({
                "proposed_concepts": [],
                "proposed_bindings": []
            })
            .to_string();
            let body = serde_json::json!({
                "choices": [{ "message": { "content": content } }],
                "usage": { "prompt_tokens": 50, "completion_tokens": 10 }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    // Non-interactive paid BYOK without `--yes` must fail cleanly and advise `--dry-run` / `--yes`.
    let refused = repo.run_grafr_with_env(
        &[
            "enrich",
            "--provider",
            "openai",
            "--model",
            "gpt-4o-mini",
            "--endpoint",
            &base_url,
        ],
        &[("OPENAI_API_KEY", "sk-test-confirm")],
    );
    refused.assert_failure();
    assert!(
        refused.stderr.contains("--dry-run") && refused.stderr.contains("--yes"),
        "expected non-interactive refusal advising --dry-run and --yes, got: {}",
        refused.stderr
    );
    assert_eq!(
        *hit_count.lock().unwrap(),
        0,
        "refused enrich must not hit external HTTP endpoint"
    );

    // Passing `--yes` proceeds cleanly to the endpoint.
    repo.run_grafr_with_env(
        &[
            "enrich",
            "--provider",
            "openai",
            "--model",
            "gpt-4o-mini",
            "--endpoint",
            &base_url,
            "--yes",
            "--json",
        ],
        &[("OPENAI_API_KEY", "sk-test-confirm")],
    )
    .assert_success();
    assert_eq!(*hit_count.lock().unwrap(), 1);

    let _ = srv.join();
}
