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

    // 2. Cause Semantic Drift on `verify_token` (which is `curated`).
    repo.write_file(
        "src/accounts/auth.rs",
        r#"pub fn verify_token(token: &str, audience: &str) -> bool {
    !token.is_empty() && !audience.is_empty()
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();

    // (a) Default `--drifted-only` skips protected curated bindings before LLM spend.
    let drifted_dry = repo
        .run_grafr(&["enrich", "--drifted-only", "--dry-run", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        drifted_dry["entities_count"].as_u64(),
        Some(0),
        "--drifted-only without --refresh-curated must skip protected curated entities"
    );
    assert_eq!(
        drifted_dry["skipped_curated_entities"].as_u64(),
        Some(1),
        "--drifted-only must report skipped_curated_entities"
    );

    let drifted_live_noop = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions {
                drifted_only: true,
                ..EnrichOptions::default()
            },
            &secrets,
            Some(&fake_llm),
        ))
        .expect("live drifted-only run skips curated entity without spending tokens");
    assert_eq!(drifted_live_noop.entities_count, 0);
    assert_eq!(drifted_live_noop.skipped_curated_entities, 1);
    assert_eq!(drifted_live_noop.proposed_bindings_written, 0);
    let verify_state_before = sparql_rows(
        repo,
        "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?c ?d WHERE { GRAPH <urn:grafr:graph:semantic> { ?b gr:subjectEntity <urn:grafr:entity:src/accounts/auth.rs#verify_token> ; gr:curationState ?c ; gr:driftState ?d } }",
    );
    assert_eq!(verify_state_before.len(), 1);
    assert_eq!(verify_state_before[0]["c"], "curated");
    assert_eq!(verify_state_before[0]["d"], "drifted");

    // (b) `--refresh-curated` without `--drifted-only` is rejected explicitly.
    let err = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions {
                refresh_curated: true,
                ..EnrichOptions::default()
            },
            &secrets,
            Some(&fake_llm),
        ))
        .expect_err("--refresh-curated must require --drifted-only");
    assert!(
        err.to_string().contains("--drifted-only"),
        "unexpected error: {err}"
    );

    // (c) `--drifted-only --refresh-curated` replaces drifted curated binding with fresh
    // `inferred` + `verified` binding while keeping any verified curated binding protected.
    let drifted_opt_in_dry = repo
        .run_grafr(&[
            "enrich",
            "--drifted-only",
            "--refresh-curated",
            "--dry-run",
            "--json",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(drifted_opt_in_dry["entities_count"].as_u64(), Some(1));
    assert_eq!(
        drifted_opt_in_dry["skipped_curated_entities"].as_u64(),
        Some(0)
    );

    // Add a separate verified curated binding on `search_products` and verify it stays protected
    // even if the LLM attempts to overwrite it during `--drifted-only --refresh-curated`.
    let _ = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions {
                unmapped_only: true,
                ..EnrichOptions::default()
            },
            &secrets,
            Some(&fake_llm),
        ))
        .expect("enrich search_products");
    repo.run_grafr(&[
        "curate",
        "promote",
        "urn:grafr:entity:src/catalog/search.rs#search_products",
    ])
    .assert_success();

    let refresh_llm = FakeLlmProvider::new("fake-offline", "refresh-curated-test")
        .with_fixed_response(grafr_core::adapters::EnrichmentResponse {
            proposed_concepts: vec![],
            proposed_bindings: vec![
                grafr_core::adapters::SemanticBindingProposal {
                    subject_entity_iri: "urn:grafr:entity:src/accounts/auth.rs#verify_token"
                        .to_string(),
                    concept_slug: "accounts".to_string(),
                    rationale: Some("Refreshed after audience parameter was added.".to_string()),
                },
                grafr_core::adapters::SemanticBindingProposal {
                    subject_entity_iri: "urn:grafr:entity:src/catalog/search.rs#search_products"
                        .to_string(),
                    concept_slug: "accounts".to_string(),
                    rationale: Some("Must not overwrite verified curated binding.".to_string()),
                },
            ],
            usage: grafr_core::adapters::TokenUsage {
                input_tokens: 100,
                output_tokens: 40,
            },
        });

    let refreshed = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions {
                drifted_only: true,
                refresh_curated: true,
                ..EnrichOptions::default()
            },
            &secrets,
            Some(&refresh_llm),
        ))
        .expect("refresh drifted curated entity");
    assert_eq!(refreshed.entities_count, 1);
    assert_eq!(refreshed.proposed_bindings_written, 1);
    assert_eq!(refreshed.skipped_curated_bindings, 1);

    let verify_state_after = sparql_rows(
        repo,
        "PREFIX gr: <https://grafr.dev/ontology/core#> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> SELECT ?c ?d ?cm WHERE { GRAPH <urn:grafr:graph:semantic> { ?b gr:subjectEntity <urn:grafr:entity:src/accounts/auth.rs#verify_token> ; gr:curationState ?c ; gr:driftState ?d ; rdfs:comment ?cm } }",
    );
    assert_eq!(verify_state_after.len(), 1);
    assert_eq!(verify_state_after[0]["c"], "inferred");
    assert_eq!(verify_state_after[0]["d"], "verified");
    assert_eq!(
        verify_state_after[0]["cm"],
        "Refreshed after audience parameter was added."
    );

    let search_state_after = sparql_rows(
        repo,
        "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?c ?d ?concept WHERE { GRAPH <urn:grafr:graph:semantic> { ?b gr:subjectEntity <urn:grafr:entity:src/catalog/search.rs#search_products> ; gr:curationState ?c ; gr:driftState ?d ; gr:boundConcept ?concept } }",
    );
    assert_eq!(search_state_after.len(), 1);
    assert_eq!(search_state_after[0]["c"], "curated");
    assert_eq!(search_state_after[0]["d"], "verified");
    assert_eq!(
        search_state_after[0]["concept"],
        "urn:grafr:concept:catalog"
    );

    // (d) Drift the now-`inferred` `verify_token` again -> `--drifted-only` WITHOUT
    // `--refresh-curated` selects and refreshes it cleanly!
    repo.write_file(
        "src/accounts/auth.rs",
        r#"pub fn verify_token(token: &str, audience: &str, issuer: &str) -> bool {
    !token.is_empty() && !audience.is_empty() && !issuer.is_empty()
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();
    let drifted_inferred_dry = repo
        .run_grafr(&["enrich", "--drifted-only", "--dry-run", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(drifted_inferred_dry["entities_count"].as_u64(), Some(1));
    assert_eq!(
        drifted_inferred_dry["skipped_curated_entities"].as_u64(),
        Some(0)
    );
    let refreshed_inferred = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions {
                drifted_only: true,
                ..EnrichOptions::default()
            },
            &secrets,
            Some(&fake_llm),
        ))
        .expect("refresh drifted inferred entity without --refresh-curated");
    assert_eq!(refreshed_inferred.entities_count, 1);
    assert_eq!(refreshed_inferred.proposed_bindings_written, 1);

    // `grafr curate promote --all` promotes & verifies cleanly.
    repo.run_grafr(&["curate", "promote", "--all"])
        .assert_success();
    let post_drifted_dry = repo
        .run_grafr(&["enrich", "--drifted-only", "--dry-run", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(post_drifted_dry["entities_count"].as_u64(), Some(0));
    assert_eq!(
        post_drifted_dry["skipped_curated_entities"].as_u64(),
        Some(0)
    );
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

#[cfg(unix)]
fn write_exec_stub(path: &std::path::Path, script_body: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(path, script_body).expect("write stub script");
    let mut perms = std::fs::metadata(path)
        .expect("stat stub script")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).expect("chmod stub script");
}

#[cfg(unix)]
#[test]
fn cli_agent_enrichment_supports_all_builtin_agents_and_enforces_isolation_and_curation_guards() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "src/billing.rs",
        r#"pub fn charge(amount_cents: i64) -> bool {
    amount_cents > 0
}

pub fn refund(amount_cents: i64) -> bool {
    amount_cents > 0
}
"#,
    );
    repo.run_grafr(&["init"]).assert_success();
    let ontology_before = repo.read_file(".grafr/ontology.ttl");
    let worktree_canon = std::fs::canonicalize(repo.path()).expect("canonical worktree");

    let charge_iri = "urn:grafr:entity:src/billing.rs#charge";
    let refund_iri = "urn:grafr:entity:src/billing.rs#refund";
    let charge_fp = sparql_rows(
        repo,
        &format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?fp WHERE {{ GRAPH <urn:grafr:graph:actual> {{ <{charge_iri}> gr:interfaceFingerprint ?fp }} }}"
        ),
    )[0]["fp"]
        .clone();

    // Protect `charge` with a Curated concept & binding.
    let curated_binding =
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
            curated_binding.as_str()
        ),
    ])
    .assert_success();

    let stub_dir = tempfile::tempdir().expect("stub tempdir");
    let payload_json = serde_json::json!({
        "proposed_concepts": [
            {
                "slug": "billing",
                "pref_label": "Overwritten Billing",
                "alt_labels": [],
                "broader_slugs": [],
                "definition": "should be skipped"
            },
            {
                "slug": "refunds",
                "pref_label": "Refunds",
                "alt_labels": [],
                "broader_slugs": ["billing"],
                "definition": "Customer refund workflows"
            }
        ],
        "proposed_bindings": [
            {
                "subject_entity_iri": charge_iri,
                "concept_slug": "refunds",
                "rationale": "must be skipped because charge is curated"
            },
            {
                "subject_entity_iri": refund_iri,
                "concept_slug": "refunds",
                "rationale": "Handles customer refunds"
            }
        ]
    })
    .to_string();

    // 1. claude-cli: exact flags (NO --bare), isolated cwd, structured_output + usage, curated protection
    let claude_log = stub_dir.path().join("claude.log");
    let claude_stdin = stub_dir.path().join("claude.stdin");
    let claude_stub = stub_dir.path().join("claude-stub");
    write_exec_stub(
        &claude_stub,
        &format!(
            r#"#!/bin/sh
printf 'CWD=%s\nARGS=%s\n' "$(pwd)" "$*" > "{}"
cat > "{}"
printf '%s\n' '{}'
"#,
            claude_log.display(),
            claude_stdin.display(),
            serde_json::json!({
                "structured_output": serde_json::from_str::<serde_json::Value>(&payload_json).unwrap(),
                "usage": { "input_tokens": 310, "output_tokens": 95 }
            })
        ),
    );
    let claude_report = repo
        .run_grafr_with_env(
            &["enrich", "--provider", "claude-cli", "--yes", "--json"],
            &[("GRAFR_CLAUDE_CLI_BIN", claude_stub.to_str().unwrap())],
        )
        .assert_success()
        .stdout_json();
    assert_eq!(claude_report["provider"], "claude-cli");
    assert_eq!(claude_report["model"], "default");
    assert_eq!(claude_report["cli_only"], true);
    assert_eq!(claude_report["estimated_cost_usd"], 0.0);
    assert_eq!(claude_report["skipped_curated_concepts"], 1);
    assert_eq!(claude_report["skipped_curated_bindings"], 1);
    assert_eq!(claude_report["proposed_concepts_written"], 1);
    assert_eq!(claude_report["proposed_bindings_written"], 1);
    assert_eq!(claude_report["usage"]["input_tokens"], 310);
    assert_eq!(claude_report["usage"]["output_tokens"], 95);

    let claude_log_raw = std::fs::read_to_string(&claude_log).unwrap();
    assert!(claude_log_raw.contains("-p"));
    assert!(claude_log_raw.contains("--output-format json"));
    assert!(claude_log_raw.contains("--json-schema"));
    assert!(claude_log_raw.contains("--tools"));
    assert!(claude_log_raw.contains("--strict-mcp-config"));
    assert!(claude_log_raw.contains("--setting-sources user"));
    assert!(claude_log_raw.contains("--no-session-persistence"));
    assert!(!claude_log_raw.contains("--bare"));
    assert!(!claude_log_raw.contains(&format!("CWD={}", worktree_canon.display())));
    assert!(
        std::fs::read_to_string(&claude_stdin)
            .unwrap()
            .contains(refund_iri)
    );
    assert_eq!(repo.read_file(".grafr/ontology.ttl"), ontology_before);
    let vocab_raw = repo.read_file(".grafr/vocabulary.ttl");
    assert_no_blank_nodes_in_turtle("vocabulary.ttl after claude-cli", &vocab_raw);
    assert!(vocab_raw.contains("urn:grafr:agent:claude-cli:default"));
    assert!(vocab_raw.contains("\"Billing\""));
    assert!(!vocab_raw.contains("Overwritten Billing"));

    // 2. codex-cli: read-only sandbox, ephemeral, output-schema, output-last-message
    let codex_log = stub_dir.path().join("codex.log");
    let codex_stub = stub_dir.path().join("codex-stub");
    write_exec_stub(
        &codex_stub,
        &format!(
            r#"#!/bin/sh
OUT_FILE=""
PREV=""
for ARG in "$@"; do
  if [ "$PREV" = "--output-last-message" ]; then
    OUT_FILE="$ARG"
  fi
  PREV="$ARG"
done
printf 'CWD=%s\nARGS=%s\n' "$(pwd)" "$*" > "{}"
cat >/dev/null
printf '%s\n' '{}' > "$OUT_FILE"
"#,
            codex_log.display(),
            payload_json
        ),
    );
    let codex_report = repo
        .run_grafr_with_env(
            &["enrich", "--provider", "codex-cli", "--yes", "--json"],
            &[("GRAFR_CODEX_CLI_BIN", codex_stub.to_str().unwrap())],
        )
        .assert_success()
        .stdout_json();
    assert_eq!(codex_report["provider"], "codex-cli");
    assert_eq!(codex_report["cli_only"], true);
    let codex_log_raw = std::fs::read_to_string(&codex_log).unwrap();
    assert!(codex_log_raw.contains("exec"));
    assert!(codex_log_raw.contains("--sandbox read-only"));
    assert!(codex_log_raw.contains("--skip-git-repo-check"));
    assert!(codex_log_raw.contains("--ephemeral"));
    assert!(codex_log_raw.contains("--output-schema"));
    assert!(codex_log_raw.contains("--output-last-message"));
    assert!(!codex_log_raw.contains(&format!("CWD={}", worktree_canon.display())));

    // 3. agy: stream-json stdin/stdout, --mode plan --sandbox --disable-slash-commands (NO -p), ERROR handling
    let agy_log = stub_dir.path().join("agy.log");
    let agy_stdin = stub_dir.path().join("agy.stdin");
    let agy_stub = stub_dir.path().join("agy-stub");
    let agy_result_line = serde_json::json!({
        "event": "result",
        "result": {
            "status": "SUCCESS",
            "structured_output": serde_json::from_str::<serde_json::Value>(&payload_json).unwrap(),
            "usage": { "input_tokens": 420, "output_tokens": 77 }
        }
    })
    .to_string();
    write_exec_stub(
        &agy_stub,
        &format!(
            r#"#!/bin/sh
printf 'CWD=%s\nARGS=%s\n' "$(pwd)" "$*" > "{}"
cat > "{}"
printf '%s\n' '{{"event":"init","init":{{}}}}'
printf '%s\n' '{}'
"#,
            agy_log.display(),
            agy_stdin.display(),
            agy_result_line
        ),
    );
    let agy_report = repo
        .run_grafr_with_env(
            &["enrich", "--provider", "agy", "--yes", "--json"],
            &[("GRAFR_AGY_BIN", agy_stub.to_str().unwrap())],
        )
        .assert_success()
        .stdout_json();
    assert_eq!(agy_report["provider"], "agy");
    assert_eq!(agy_report["model"], "default");
    assert_eq!(agy_report["cli_only"], true);
    assert_eq!(agy_report["usage"]["input_tokens"], 420);
    assert_eq!(agy_report["usage"]["output_tokens"], 77);
    let agy_log_raw = std::fs::read_to_string(&agy_log).unwrap();
    assert!(agy_log_raw.contains("--input-format stream-json"));
    assert!(agy_log_raw.contains("--output-format stream-json"));
    assert!(agy_log_raw.contains("--json-schema"));
    assert!(agy_log_raw.contains("--mode plan"));
    assert!(agy_log_raw.contains("--sandbox"));
    assert!(agy_log_raw.contains("--disable-slash-commands"));
    assert!(!agy_log_raw.contains(" -p "));
    assert!(!agy_log_raw.contains(&format!("CWD={}", worktree_canon.display())));
    let agy_stdin_raw = std::fs::read_to_string(&agy_stdin).unwrap();
    let agy_ndjson: serde_json::Value =
        serde_json::from_str(agy_stdin_raw.trim()).expect("agy stdin NDJSON");
    assert_eq!(agy_ndjson["event"], "user");
    assert!(
        agy_ndjson["message"]["content"]
            .as_str()
            .unwrap()
            .contains(refund_iri)
    );
    assert!(
        repo.read_file(".grafr/vocabulary.ttl")
            .contains("urn:grafr:agent:agy:default")
    );

    let agy_err_stub = stub_dir.path().join("agy-err-stub");
    write_exec_stub(
        &agy_err_stub,
        r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"event":"result","result":{"status":"ERROR","error":"authentication required"}}'
"#,
    );
    let agy_err_out = repo.run_grafr_with_env(
        &["enrich", "--provider", "agy", "--yes"],
        &[("GRAFR_AGY_BIN", agy_err_stub.to_str().unwrap())],
    );
    agy_err_out.assert_failure();
    assert!(agy_err_out.stderr.contains("authentication required"));

    // 4. opencode-cli: run --format json --archived (NO --auto), JSONL text + step_finish tokens
    let opencode_log = stub_dir.path().join("opencode.log");
    let opencode_stub = stub_dir.path().join("opencode-stub");
    let opencode_text_event = serde_json::json!({
        "type": "text",
        "part": { "text": payload_json }
    })
    .to_string();
    write_exec_stub(
        &opencode_stub,
        &format!(
            r#"#!/bin/sh
printf 'CWD=%s\nARGS=%s\n' "$(pwd)" "$*" > "{}"
cat >/dev/null
printf '%s\n' '{}'
printf '%s\n' '{{"type":"step_finish","part":{{"tokens":{{"input":222,"output":44}}}}}}'
"#,
            opencode_log.display(),
            opencode_text_event
        ),
    );
    let opencode_report = repo
        .run_grafr_with_env(
            &["enrich", "--provider", "opencode-cli", "--yes", "--json"],
            &[("GRAFR_OPENCODE_CLI_BIN", opencode_stub.to_str().unwrap())],
        )
        .assert_success()
        .stdout_json();
    assert_eq!(opencode_report["provider"], "opencode-cli");
    assert_eq!(opencode_report["usage"]["input_tokens"], 222);
    assert_eq!(opencode_report["usage"]["output_tokens"], 44);
    let opencode_log_raw = std::fs::read_to_string(&opencode_log).unwrap();
    assert!(opencode_log_raw.contains("run --format json --archived"));
    assert!(!opencode_log_raw.contains("--auto"));
    assert!(!opencode_log_raw.contains(&format!("CWD={}", worktree_canon.display())));

    // 5. Confirmation gate via flag and via `.grafr/config.toml` (omitted `model`).
    let guard_marker = stub_dir.path().join("should-not-exist");
    let guard_stub = stub_dir.path().join("guard-stub");
    write_exec_stub(
        &guard_stub,
        &format!("#!/bin/sh\ntouch \"{}\"\nexit 1\n", guard_marker.display()),
    );
    let refused_flag = repo.run_grafr_with_env(
        &["enrich", "--provider", "agy"],
        &[("GRAFR_AGY_BIN", guard_stub.to_str().unwrap())],
    );
    refused_flag.assert_failure();
    assert!(refused_flag.stderr.contains("--dry-run") && refused_flag.stderr.contains("--yes"));
    assert!(
        !guard_marker.exists(),
        "refused CLI-agent enrich must not spawn subprocess"
    );

    repo.write_file(".grafr/config.toml", "[enrichment]\nprovider = \"agy\"\n");
    let refused_cfg = repo.run_grafr_with_env(
        &["enrich"],
        &[("GRAFR_AGY_BIN", guard_stub.to_str().unwrap())],
    );
    refused_cfg.assert_failure();
    assert!(refused_cfg.stderr.contains("config.toml"));
    assert!(!guard_marker.exists());

    // 6. custom-cli (`--command`): direct argv (no shell expansion), env file contract, mismatched flags rejected
    let custom_script = stub_dir.path().join("custom-enrich.sh");
    let custom_meta = stub_dir.path().join("custom.meta");
    write_exec_stub(
        &custom_script,
        &format!(
            r#"#!/bin/sh
printf 'ARG1=%s\nREQ_EXISTS=%s\nSCHEMA_EXISTS=%s\n' "$1" "$(test -f "$GRAFR_ENRICHMENT_REQUEST_FILE" && echo yes || echo no)" "$(test -f "$GRAFR_ENRICHMENT_SCHEMA_FILE" && echo yes || echo no)" > "{}"
cat >/dev/null
printf '%s\n' '{}'
"#,
            custom_meta.display(),
            payload_json
        ),
    );
    let custom_cmd = format!(
        "{} '$(touch {}/pwned);literal'",
        custom_script.display(),
        stub_dir.path().display()
    );
    let custom_report = repo
        .run_grafr(&["enrich", "--command", &custom_cmd, "--yes", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(custom_report["provider"], "custom-cli");
    assert_eq!(custom_report["model"], "default");
    assert_eq!(custom_report["cli_only"], true);
    assert!(
        !stub_dir.path().join("pwned").exists(),
        "custom --command must execute argv directly without shell expansion"
    );
    let custom_meta_raw = std::fs::read_to_string(&custom_meta).unwrap();
    assert!(custom_meta_raw.contains("REQ_EXISTS=yes"));
    assert!(custom_meta_raw.contains("SCHEMA_EXISTS=yes"));
    assert!(custom_meta_raw.contains(";literal"));

    // Reject whitespace-only `--command`, mismatched `--provider` with `--command`, and `--endpoint` with CLI agents.
    repo.run_grafr(&["enrich", "--command", "   ", "--dry-run"])
        .assert_failure();
    repo.run_grafr(&[
        "enrich",
        "--provider",
        "openai",
        "--command",
        "echo {}",
        "--dry-run",
    ])
    .assert_failure();
    repo.run_grafr(&[
        "enrich",
        "--provider",
        "agy",
        "--endpoint",
        "http://127.0.0.1:9",
        "--dry-run",
    ])
    .assert_failure();

    // 7. Timeout & missing binary handling.
    let sleep_stub = stub_dir.path().join("sleep-stub");
    write_exec_stub(&sleep_stub, "#!/bin/sh\nsleep 5\n");
    let timeout_out = repo.run_grafr_with_env(
        &["enrich", "--provider", "agy", "--yes"],
        &[
            ("GRAFR_AGY_BIN", sleep_stub.to_str().unwrap()),
            ("GRAFR_CLI_ENRICH_TIMEOUT_SECS", "1"),
        ],
    );
    timeout_out.assert_failure();
    assert!(timeout_out.stderr.contains("timed out"));

    let missing_out = repo.run_grafr_with_env(
        &["enrich", "--provider", "agy", "--yes"],
        &[("GRAFR_AGY_BIN", "/nonexistent/grafr-missing-agy-binary")],
    );
    missing_out.assert_failure();
    assert!(missing_out.stderr.contains("not found"));

    // 8. `grafr secret status` accepts CLI agents (required=false) and rejects `set`.
    let secret_status = repo
        .run_grafr(&["secret", "status", "--provider", "agy", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(secret_status["providers"][0]["provider"], "agy");
    assert_eq!(secret_status["providers"][0]["required"], false);
    assert_eq!(secret_status["providers"][0]["source"], "none");
    repo.run_grafr(&["secret", "set", "agy"]).assert_failure();
}

#[test]
fn doc_summary_flows_into_enrichment_request_and_binding_rationale_surfaces_in_semantic_context() {
    use grafr_core::daemon::client::DaemonClient;
    use grafr_core::store::GrafrStore;
    use grafr_mcp::context::get_semantic_context_in_store;
    use grafr_semantic::backend::SemanticBackend;
    use grafr_semantic::enrich::{EnrichOptions, run_enrichment};
    use grafr_test_support::{FakeLlmProvider, InMemorySecretStore};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"payments-doc-flow\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/payments/hold.rs",
        "//! Card authorization hold helpers.\n\
         \n\
         /// Authorizes a temporary card hold before settlement.\n\
         pub fn authorize_hold(amount_cents: i64) -> bool {\n\
             amount_cents > 0\n\
         }\n",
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

    rt.block_on(run_enrichment(
        repo.path(),
        &backend,
        &EnrichOptions::default(),
        &secrets,
        Some(&fake_llm),
    ))
    .expect("enrichment via FakeLlmProvider");

    let recorded = fake_llm.recorded_requests();
    assert_eq!(recorded.len(), 1);
    let hold_iri = "urn:grafr:entity:src/payments/hold.rs#authorize_hold";
    let hold_input = recorded[0]
        .entities
        .iter()
        .find(|e| e.entity_iri == hold_iri)
        .expect("authorize_hold included in EnrichmentRequest");
    assert_eq!(
        hold_input.doc_summary.as_deref(),
        Some("Authorizes a temporary card hold before settlement.")
    );

    // Stop daemon so we can inspect the Oxigraph store directly through `grafr_mcp::context`.
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    let store = GrafrStore::open_worktree(repo.path()).expect("open worktree store");
    let ctx =
        get_semantic_context_in_store(&store, hold_iri, 1, false).expect("get semantic context");

    let hold_summary = ctx
        .entities
        .iter()
        .find(|e| e.entity_iri == hold_iri)
        .expect("authorize_hold present in semantic context");
    assert_eq!(
        hold_summary.doc_summary.as_deref(),
        Some("Authorizes a temporary card hold before settlement.")
    );
    assert_eq!(hold_summary.start_line, Some(4));
    assert_eq!(hold_summary.end_line, Some(6));
    assert_eq!(hold_summary.semantic_bindings.len(), 1);
    assert_eq!(
        hold_summary.semantic_bindings[0].rationale.as_deref(),
        Some("Deterministic binding for authorize_hold")
    );
}

#[test]
fn batched_enrichment_carries_forward_concepts_and_unmapped_only_resumes_remaining_entities() {
    use grafr_core::adapters::{
        BoxFuture, DomainConceptProposal, EnrichmentRequest, EnrichmentResponse, LlmProvider,
        LlmProviderError, SemanticBindingProposal, TokenUsage,
    };
    use grafr_core::daemon::client::DaemonClient;
    use grafr_semantic::backend::SemanticBackend;
    use grafr_semantic::enrich::{EnrichOptions, run_enrichment};
    use grafr_test_support::InMemorySecretStore;
    use std::sync::Mutex;

    struct BatchRecordingLlm {
        requests: Mutex<Vec<EnrichmentRequest>>,
    }

    impl LlmProvider for BatchRecordingLlm {
        fn provider_name(&self) -> &str {
            "fake-offline"
        }

        fn model_name(&self) -> &str {
            "batch-recorder-v1"
        }

        fn estimate_tokens(&self, request: &EnrichmentRequest) -> TokenUsage {
            TokenUsage {
                input_tokens: 10 + request.entities.len() as u64 * 5,
                output_tokens: request.entities.len() as u64 * 10,
            }
        }

        fn induce_domain_semantics<'a>(
            &'a self,
            request: &'a EnrichmentRequest,
        ) -> BoxFuture<'a, Result<EnrichmentResponse, LlmProviderError>> {
            self.requests.lock().unwrap().push(request.clone());
            let batch_num = self.requests.lock().unwrap().len();
            let slug = if batch_num == 1 {
                "billing-core"
            } else {
                "orders-core"
            };
            let label = if batch_num == 1 {
                "Billing Core"
            } else {
                "Orders Core"
            };
            let proposed_concepts = vec![DomainConceptProposal {
                slug: slug.to_string(),
                pref_label: label.to_string(),
                alt_labels: vec![],
                broader_slugs: vec![],
                definition: Some(format!("Business capability for {label}.")),
            }];
            let proposed_bindings = request
                .entities
                .iter()
                .map(|e| SemanticBindingProposal {
                    subject_entity_iri: e.entity_iri.clone(),
                    concept_slug: slug.to_string(),
                    rationale: Some(format!("Handles {}", e.qualified_name)),
                })
                .collect();
            let usage = self.estimate_tokens(request);
            Box::pin(async move {
                Ok(EnrichmentResponse {
                    proposed_concepts,
                    proposed_bindings,
                    usage,
                })
            })
        }
    }

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"batch-enrich-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/a_billing.rs",
        "pub fn bill_one() -> i32 { 1 }\npub fn bill_two() -> i32 { 2 }\n",
    );
    repo.write_file(
        "src/b_orders.rs",
        "pub fn order_one() -> i32 { 1 }\npub fn order_two() -> i32 { 2 }\n",
    );
    repo.run_grafr(&["init"]).assert_success();

    let client = DaemonClient::for_worktree(repo.path());
    let backend = SemanticBackend::Daemon {
        client: &client,
        daemon_exe: ws.grafr_bin(),
    };
    let secrets = InMemorySecretStore::new();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    // 1. Combining `drifted_only` and `unmapped_only` is rejected explicitly.
    let conflict_llm = BatchRecordingLlm {
        requests: Mutex::new(Vec::new()),
    };
    let conflict = rt.block_on(run_enrichment(
        repo.path(),
        &backend,
        &EnrichOptions {
            drifted_only: true,
            unmapped_only: true,
            ..EnrichOptions::default()
        },
        &secrets,
        Some(&conflict_llm),
    ));
    assert!(
        conflict.is_err(),
        "drifted_only + unmapped_only must be rejected"
    );

    // 2. Module-aligned batching with batch_size=2 runs 3 batches (Cargo.toml, a_billing.rs, b_orders.rs)
    // and carries concepts induced in batch 1 into `existing_concepts` of batch 2+.
    let llm = BatchRecordingLlm {
        requests: Mutex::new(Vec::new()),
    };
    let report = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions {
                batch_size: Some(2),
                ..EnrichOptions::default()
            },
            &secrets,
            Some(&llm),
        ))
        .expect("batched enrichment");
    assert_eq!(report.batches_count, 3);
    assert_eq!(report.entities_count, 5);
    assert_eq!(report.proposed_bindings_written, 5);
    assert_eq!(report.unbound_entities_remaining, 0);

    let recorded = llm.requests.lock().unwrap().clone();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].entities.len(), 1); // Cargo.toml
    assert_eq!(recorded[1].entities.len(), 2); // src/a_billing.rs kept together
    assert_eq!(recorded[2].entities.len(), 2); // src/b_orders.rs kept together
    assert!(
        recorded[1]
            .existing_concepts
            .iter()
            .any(|c| c.concept_iri == "urn:grafr:concept:billing-core"),
        "batch 2 must receive concepts induced by batch 1"
    );

    // 3. Add one new file and verify `--unmapped-only` sends ONLY the newly added entity.
    repo.write_file("src/c_refunds.rs", "pub fn refund_one() -> i32 { 1 }\n");
    let resume_llm = BatchRecordingLlm {
        requests: Mutex::new(Vec::new()),
    };
    let resume_report = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions {
                unmapped_only: true,
                batch_size: Some(10),
                ..EnrichOptions::default()
            },
            &secrets,
            Some(&resume_llm),
        ))
        .expect("unmapped_only enrichment");
    assert_eq!(resume_report.entities_count, 1);
    assert_eq!(resume_report.batches_count, 1);
    assert_eq!(resume_report.proposed_bindings_written, 1);
    assert_eq!(resume_report.unbound_entities_remaining, 0);

    let resume_recorded = resume_llm.requests.lock().unwrap().clone();
    assert_eq!(resume_recorded.len(), 1);
    assert_eq!(
        resume_recorded[0].entities[0].entity_iri,
        "urn:grafr:entity:src/c_refunds.rs#refund_one"
    );
}

#[test]
fn default_enrichment_excludes_tests_and_two_pass_locks_taxonomy_and_drops_invalid_binding() {
    use grafr_core::adapters::{
        BoxFuture, DomainConceptProposal, EnrichmentRequest, EnrichmentResponse, LlmProvider,
        LlmProviderError, SemanticBindingProposal, TokenUsage,
    };
    use grafr_core::daemon::client::DaemonClient;
    use grafr_semantic::backend::SemanticBackend;
    use grafr_semantic::enrich::{EnrichOptions, run_enrichment};
    use grafr_test_support::InMemorySecretStore;
    use std::sync::Mutex;

    struct TwoPassFakeLlm {
        requests: Mutex<Vec<EnrichmentRequest>>,
    }

    impl LlmProvider for TwoPassFakeLlm {
        fn provider_name(&self) -> &str {
            "fake-offline"
        }

        fn model_name(&self) -> &str {
            "two-pass-v1"
        }

        fn estimate_tokens(&self, request: &EnrichmentRequest) -> TokenUsage {
            TokenUsage {
                input_tokens: 20 + request.entities.len() as u64 * 4,
                output_tokens: 15 + request.entities.len() as u64 * 6,
            }
        }

        fn induce_domain_semantics<'a>(
            &'a self,
            request: &'a EnrichmentRequest,
        ) -> BoxFuture<'a, Result<EnrichmentResponse, LlmProviderError>> {
            let mut guard = self.requests.lock().unwrap();
            let call_idx = guard.len();
            guard.push(request.clone());
            drop(guard);

            let usage = self.estimate_tokens(request);
            let resp = if call_idx == 0 {
                // Pass 1: global module overview induces locked taxonomy.
                EnrichmentResponse {
                    proposed_concepts: vec![
                        DomainConceptProposal {
                            slug: "billing".to_string(),
                            pref_label: "Billing".to_string(),
                            alt_labels: vec![],
                            broader_slugs: vec![],
                            definition: Some("Handles customer charges and receipts.".to_string()),
                        },
                        DomainConceptProposal {
                            slug: "orders".to_string(),
                            pref_label: "Orders".to_string(),
                            alt_labels: vec![],
                            broader_slugs: vec![],
                            definition: Some("Tracks customer orders end-to-end.".to_string()),
                        },
                    ],
                    proposed_bindings: vec![],
                    usage,
                }
            } else {
                // Pass 2: attempts to overwrite `billing` definition (must be ignored!) and
                // injects one bogus binding in batch 1 (must be dropped, not abort the whole run).
                let mut bindings: Vec<SemanticBindingProposal> = request
                    .entities
                    .iter()
                    .map(|e| SemanticBindingProposal {
                        subject_entity_iri: e.entity_iri.clone(),
                        concept_slug: if e.repo_path.contains("orders") {
                            "orders".to_string()
                        } else {
                            "billing".to_string()
                        },
                        rationale: Some(format!("Supports {}", e.qualified_name)),
                    })
                    .collect();
                if call_idx == 1 {
                    bindings.push(SemanticBindingProposal {
                        subject_entity_iri: "urn:grafr:entity:src/does_not_exist.rs#ghost"
                            .to_string(),
                        concept_slug: "billing".to_string(),
                        rationale: Some("Invalid phantom symbol".to_string()),
                    });
                }
                EnrichmentResponse {
                    proposed_concepts: vec![DomainConceptProposal {
                        slug: "billing".to_string(),
                        pref_label: "Renamed Billing".to_string(),
                        alt_labels: vec![],
                        broader_slugs: vec![],
                        definition: Some("OVERWRITTEN DEFINITION".to_string()),
                    }],
                    proposed_bindings: bindings,
                    usage,
                }
            };
            Box::pin(async move { Ok(resp) })
        }
    }

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"two-pass-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/billing.rs",
        "pub fn charge() -> i32 { 1 }\npub fn refund() -> i32 { 2 }\n",
    );
    repo.write_file(
        "src/orders.rs",
        "pub fn create_order() -> i32 { 3 }\npub fn cancel_order() -> i32 { 4 }\n",
    );
    repo.write_file(
        "tests/fixtures/sample.rs",
        "pub fn fake_fixture_fn() -> i32 { 99 }\n",
    );
    repo.write_file(
        "web/app.test.ts",
        "export function helperTest() { return 1; }\n",
    );
    repo.run_grafr(&["init"]).assert_success();

    let client = DaemonClient::for_worktree(repo.path());
    let backend = SemanticBackend::Daemon {
        client: &client,
        daemon_exe: ws.grafr_bin(),
    };
    let secrets = InMemorySecretStore::new();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    let llm = TwoPassFakeLlm {
        requests: Mutex::new(Vec::new()),
    };
    let report = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions {
                two_pass: Some(true),
                batch_size: Some(2),
                ..EnrichOptions::default()
            },
            &secrets,
            Some(&llm),
        ))
        .expect("two-pass enrichment succeeds while dropping stray invalid binding");

    assert!(report.two_pass_taxonomy_used);
    assert_eq!(report.skipped_test_entities, 2);
    assert_eq!(report.entities_count, 5); // Cargo.toml + 2 billing + 2 orders
    assert_eq!(report.dropped_invalid_bindings, 1);
    assert_eq!(report.proposed_bindings_written, 5);
    assert_eq!(report.unbound_entities_remaining, 0);

    let vocab = repo.read_file(".grafr/vocabulary.ttl");
    assert!(vocab.contains("Handles customer charges and receipts."));
    assert!(!vocab.contains("OVERWRITTEN DEFINITION"));
    assert!(!vocab.contains("Renamed Billing"));

    assert!(!repo.path().join(".grafr/semantic/tests.trig").exists());
    assert!(!repo.path().join(".grafr/semantic/web.trig").exists());

    // Opting in with `include_tests: true` surfaces the excluded fixture & test entities.
    let dry_with_tests = rt
        .block_on(run_enrichment(
            repo.path(),
            &backend,
            &EnrichOptions {
                include_tests: true,
                dry_run: true,
                ..EnrichOptions::default()
            },
            &secrets,
            Some(&llm),
        ))
        .expect("dry run with include_tests");
    assert_eq!(dry_with_tests.skipped_test_entities, 0);
    assert_eq!(dry_with_tests.entities_count, 7);
}
