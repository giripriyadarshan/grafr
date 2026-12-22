use std::collections::{BTreeMap, BTreeSet};

use grafr_test_support::{TestWorkspace, WorktreeHandle};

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

#[test]
fn init_and_index_extract_polyglot_code_entities_with_deterministic_iris_and_signatures() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "commerce-core"
version = "0.1.0"
edition = "2024"
"#,
    );
    repo.write_file(
        "src/billing/checkout.rs",
        r#"pub struct CheckoutService {
    pub merchant_id: String,
}

impl CheckoutService {
    pub fn charge(&self, amount_cents: i64) -> bool {
        let valid = amount_cents > 0;
        valid
    }
}
"#,
    );
    repo.write_file(
        "web/package.json",
        r#"{
  "name": "commerce-web",
  "version": "0.1.0"
}
"#,
    );
    repo.write_file(
        "web/src/orders.ts",
        r#"export interface Order {
  id: string;
  totalCents: number;
}

export class OrderClient {
  async fetchOrder(id: string): Promise<Order> {
    return { id, totalCents: 1500 };
  }
}

export const formatTotal = (cents: number): string => {
  return `$${(cents / 100).toFixed(2)}`;
};
"#,
    );
    repo.write_file(
        "web/src/OrderCard.tsx",
        r#"export function OrderCard(props: { label: string }) {
  return <section>{props.label}</section>;
}
"#,
    );
    repo.write_file(
        "scripts/seed.js",
        r#"export function seedDatabase(limit) {
  return limit > 0;
}
"#,
    );
    repo.write_file(
        "worker/pyproject.toml",
        r#"[project]
name = "commerce-worker"
version = "0.1.0"
dependencies = []
"#,
    );
    repo.write_file(
        "worker/processor.py",
        r#"class PaymentProcessor:
    def process(self, order_id: str) -> bool:
        return len(order_id) > 0


def normalize_currency(code: str) -> str:
    return code.strip().upper()
"#,
    );
    repo.write_file(
        "db/schema.sql",
        r#"CREATE TABLE orders (
    id BIGINT PRIMARY KEY,
    total_cents BIGINT NOT NULL
);
"#,
    );

    // 1. `grafr init` indexes the polyglot repository into `urn:grafr:graph:actual`.
    repo.run_grafr(&["init"]).assert_success();

    let entities = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?entity ?type WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?entity a ?type .
            }
        }
        "#,
    );

    let mut types_by_iri: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in &entities {
        types_by_iri
            .entry(row["entity"].clone())
            .or_default()
            .insert(row["type"].clone());
    }

    let gr = |local: &str| format!("https://grafr.dev/ontology/core#{local}");
    let assert_has_type = |iri: &str, expected_local: &str| {
        let expected_type = gr(expected_local);
        let actual = types_by_iri.get(iri).cloned().unwrap_or_default();
        assert!(
            actual.contains(&expected_type) && actual.contains(&gr("CodeEntity")),
            "expected {iri} to have rdf:type {expected_local} and CodeEntity, got {actual:?}"
        );
    };

    // Modules (including manifests)
    for mod_iri in [
        "urn:grafr:entity:Cargo.toml",
        "urn:grafr:entity:src/billing/checkout.rs",
        "urn:grafr:entity:web/package.json",
        "urn:grafr:entity:web/src/orders.ts",
        "urn:grafr:entity:web/src/OrderCard.tsx",
        "urn:grafr:entity:scripts/seed.js",
        "urn:grafr:entity:worker/pyproject.toml",
        "urn:grafr:entity:worker/processor.py",
        "urn:grafr:entity:db/schema.sql",
    ] {
        assert_has_type(mod_iri, "Module");
    }

    // TypeDefinitions
    for type_iri in [
        "urn:grafr:entity:src/billing/checkout.rs#CheckoutService",
        "urn:grafr:entity:web/src/orders.ts#Order",
        "urn:grafr:entity:web/src/orders.ts#OrderClient",
        "urn:grafr:entity:worker/processor.py#PaymentProcessor",
    ] {
        assert_has_type(type_iri, "TypeDefinition");
    }

    // Callables
    for fn_iri in [
        "urn:grafr:entity:src/billing/checkout.rs#CheckoutService::charge",
        "urn:grafr:entity:web/src/orders.ts#OrderClient::fetchOrder",
        "urn:grafr:entity:web/src/orders.ts#formatTotal",
        "urn:grafr:entity:web/src/OrderCard.tsx#OrderCard",
        "urn:grafr:entity:scripts/seed.js#seedDatabase",
        "urn:grafr:entity:worker/processor.py#PaymentProcessor::process",
        "urn:grafr:entity:worker/processor.py#normalize_currency",
    ] {
        assert_has_type(fn_iri, "Callable");
    }

    // SQL DataStore
    assert_has_type("urn:grafr:entity:db/schema.sql#orders", "DataStore");

    // Verify `Module gr:defines CodeEntity` and signature / body-digest / interface-fingerprint metadata on `CheckoutService::charge`.
    let charge_meta = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?sig ?body ?fp ?vis ?lang WHERE {
            GRAPH <urn:grafr:graph:actual> {
                <urn:grafr:entity:src/billing/checkout.rs> gr:defines <urn:grafr:entity:src/billing/checkout.rs#CheckoutService::charge> .
                <urn:grafr:entity:src/billing/checkout.rs#CheckoutService::charge>
                    gr:signature ?sig ;
                    gr:bodyDigest ?body ;
                    gr:interfaceFingerprint ?fp ;
                    gr:visibility ?vis ;
                    gr:language ?lang .
            }
        }
        "#,
    );
    assert_eq!(charge_meta.len(), 1);
    let initial_sig = charge_meta[0]["sig"].clone();
    let initial_body = charge_meta[0]["body"].clone();
    let initial_fp = charge_meta[0]["fp"].clone();
    assert!(
        initial_sig.contains("pub fn charge(&self, amount_cents: i64) -> bool"),
        "unexpected Rust callable signature: {initial_sig}"
    );
    assert!(initial_body.starts_with("blake3:"));
    assert!(initial_fp.starts_with("blake3:"));
    assert_eq!(charge_meta[0]["vis"], "public");
    assert_eq!(charge_meta[0]["lang"], "rust");

    // 2. Edit internal implementation body ONLY and run `grafr index` -> `gr:signature` and `gr:interfaceFingerprint` stay identical while `gr:bodyDigest` updates.
    repo.write_file(
        "src/billing/checkout.rs",
        r#"pub struct CheckoutService {
    pub merchant_id: String,
}

impl CheckoutService {
    pub fn charge(&self, amount_cents: i64) -> bool {
        // Refactored internal threshold check without changing public contract
        amount_cents >= 50 && amount_cents <= 10_000_000
    }
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();

    let updated_meta = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?sig ?body ?fp WHERE {
            GRAPH <urn:grafr:graph:actual> {
                <urn:grafr:entity:src/billing/checkout.rs#CheckoutService::charge>
                    gr:signature ?sig ;
                    gr:bodyDigest ?body ;
                    gr:interfaceFingerprint ?fp .
            }
        }
        "#,
    );
    assert_eq!(updated_meta.len(), 1);
    assert_eq!(
        updated_meta[0]["sig"], initial_sig,
        "public signature must remain stable across internal body edits"
    );
    assert_eq!(
        updated_meta[0]["fp"], initial_fp,
        "interface fingerprint must remain stable across internal body edits"
    );
    assert_ne!(
        updated_meta[0]["body"], initial_body,
        "local body digest must change when internal implementation body changes"
    );

    // 3. Stop daemon, wipe disposable `.grafr/db/` cache, and verify daemon startup auto-indexes `urn:grafr:graph:actual`.
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    std::fs::remove_dir_all(repo.grafr_dir().join("db")).expect("wipe disposable cache");

    let cold_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            "ASK { GRAPH <urn:grafr:graph:actual> { <urn:grafr:entity:db/schema.sql#orders> ?p ?o } }",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(cold_ask["boolean"], true);
}

#[test]
fn cross_file_symbol_resolution_distinguishes_resolved_imports_from_heuristic_receiver_calls() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "billing-app"
version = "0.1.0"
edition = "2024"
"#,
    );
    repo.write_file(
        "src/lib.rs",
        "pub mod alerts;\npub mod billing;\npub mod ledger;\n",
    );
    repo.write_file(
        "src/ledger.rs",
        r#"pub fn record_entry(account: &str, cents: i64) -> bool {
    !account.is_empty() && cents > 0
}
"#,
    );
    repo.write_file(
        "src/alerts.rs",
        r#"pub struct AlertService;

impl AlertService {
    pub fn dispatch_alert(&self, _msg: &str) {}
}
"#,
    );
    repo.write_file(
        "src/billing.rs",
        r#"use crate::ledger::record_entry;

pub fn settle_invoice<T>(account: &str, cents: i64, notifier: &T) -> bool {
    let ok = record_entry(account, cents);
    notifier.dispatch_alert("settled");
    ok
}
"#,
    );

    repo.write_file(
        "web/src/tax.ts",
        r#"export function computeTax(cents: number): number {
  return Math.round(cents * 0.1);
}
"#,
    );
    repo.write_file(
        "web/src/telemetry.ts",
        r#"export class TelemetrySink {
  flushBatch(_tag: string): void {}
}
"#,
    );
    repo.write_file(
        "web/src/checkout.ts",
        r#"import { computeTax } from './tax';

export function buildReceipt(cents: number, sink: any): number {
  const tax = computeTax(cents);
  sink.flushBatch('checkout');
  return cents + tax;
}
"#,
    );

    repo.write_file(
        "worker/pricing.py",
        r#"def apply_discount(cents: int) -> int:
    return cents - 100
"#,
    );
    repo.write_file(
        "worker/audit.py",
        r#"class AuditTrail:
    def record_audit_event(self, payload: str) -> None:
        pass
"#,
    );
    repo.write_file(
        "worker/fulfillment.py",
        r#"from .pricing import apply_discount


def fulfill_order(cents: int, auditor) -> int:
    final_cents = apply_discount(cents)
    auditor.record_audit_event("fulfilled")
    return final_cents
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    let relations = sparql_rows(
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
        relations
            .iter()
            .find(|r| r["src"] == src && r["kind"] == kind && r["dst"] == dst)
            .map(|r| r["conf"].clone())
    };

    // Statically bound cross-module imports and calls -> "resolved"
    assert_eq!(
        find_conf(
            "urn:grafr:entity:src/billing.rs",
            "dependsOn",
            "urn:grafr:entity:src/ledger.rs"
        )
        .as_deref(),
        Some("resolved")
    );
    assert_eq!(
        find_conf(
            "urn:grafr:entity:src/billing.rs#settle_invoice",
            "calls",
            "urn:grafr:entity:src/ledger.rs#record_entry"
        )
        .as_deref(),
        Some("resolved")
    );

    assert_eq!(
        find_conf(
            "urn:grafr:entity:web/src/checkout.ts",
            "dependsOn",
            "urn:grafr:entity:web/src/tax.ts"
        )
        .as_deref(),
        Some("resolved")
    );
    assert_eq!(
        find_conf(
            "urn:grafr:entity:web/src/checkout.ts#buildReceipt",
            "calls",
            "urn:grafr:entity:web/src/tax.ts#computeTax"
        )
        .as_deref(),
        Some("resolved")
    );

    assert_eq!(
        find_conf(
            "urn:grafr:entity:worker/fulfillment.py",
            "dependsOn",
            "urn:grafr:entity:worker/pricing.py"
        )
        .as_deref(),
        Some("resolved")
    );
    assert_eq!(
        find_conf(
            "urn:grafr:entity:worker/fulfillment.py#fulfill_order",
            "calls",
            "urn:grafr:entity:worker/pricing.py#apply_discount"
        )
        .as_deref(),
        Some("resolved")
    );

    // Unbound receiver method calls matched by name -> "heuristic"
    assert_eq!(
        find_conf(
            "urn:grafr:entity:src/billing.rs#settle_invoice",
            "calls",
            "urn:grafr:entity:src/alerts.rs#AlertService::dispatch_alert"
        )
        .as_deref(),
        Some("heuristic")
    );
    assert_eq!(
        find_conf(
            "urn:grafr:entity:web/src/checkout.ts#buildReceipt",
            "calls",
            "urn:grafr:entity:web/src/telemetry.ts#TelemetrySink::flushBatch"
        )
        .as_deref(),
        Some("heuristic")
    );
    assert_eq!(
        find_conf(
            "urn:grafr:entity:worker/fulfillment.py#fulfill_order",
            "calls",
            "urn:grafr:entity:worker/audit.py#AuditTrail::record_audit_event"
        )
        .as_deref(),
        Some("heuristic")
    );

    // Direct `gr:dependsOn` and `gr:calls` triples materialize strictly for `resolved` edges,
    // ensuring SHACL path checks (e.g. `$this gr:dependsOn+ $this`) ignore heuristic guesses.
    let direct_resolved_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:src/billing.rs> gr:dependsOn <urn:grafr:entity:src/ledger.rs> .
                    <urn:grafr:entity:src/billing.rs#settle_invoice> gr:calls <urn:grafr:entity:src/ledger.rs#record_entry> .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(direct_resolved_ask["boolean"], true);

    let heuristic_pollutes_depends_on = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:src/billing.rs> gr:dependsOn <urn:grafr:entity:src/alerts.rs> .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(heuristic_pollutes_depends_on["boolean"], false);
}

#[test]
fn manifests_and_imports_mint_external_symbols_while_skipping_vendor_and_hidden_directories() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "order-api"
version = "0.1.0"
edition = "2024"

[dependencies]
actix-web = "4.9"
sqlx = "0.8"
"#,
    );
    repo.write_file(
        "src/db.rs",
        r#"use actix_web::web::Json;
use sqlx::PgPool;

pub async fn fetch_order_row(pool: &PgPool) -> Json<String> {
    sqlx::query("SELECT id FROM orders");
    let _ = pool;
    todo!()
}
"#,
    );

    repo.write_file(
        "web/package.json",
        r#"{
  "name": "order-ui",
  "dependencies": {
    "@prisma/client": "^6.0.0",
    "axios": "^1.7.0"
  }
}
"#,
    );
    repo.write_file(
        "web/src/client.ts",
        r#"import { PrismaClient } from '@prisma/client';
import axios from 'axios';

export async function syncRemoteOrders(db: PrismaClient): Promise<void> {
  await axios.get('/api/orders');
}
"#,
    );

    repo.write_file(
        "worker/pyproject.toml",
        r#"[project]
name = "order-worker"
version = "0.1.0"
dependencies = [
    "fastapi>=0.115.0",
    "SQLAlchemy[asyncio]~=2.0",
]
"#,
    );
    repo.write_file(
        "worker/app.py",
        r#"from fastapi import Depends, FastAPI
from sqlalchemy.ext.asyncio import AsyncSession


def build_session(dep=Depends()) -> AsyncSession:
    app = FastAPI()
    return app
"#,
    );

    // Untracked decoy source files inside vendor, build-artifact, virtualenv, and hidden directories
    // (explicitly NOT listed in .gitignore so walker exclusion itself is exercised).
    repo.write_file(
        "target/debug/build/generated.rs",
        "pub fn leaked_target_fn() {}\n",
    );
    repo.write_file(
        "node_modules/@prisma/client/index.ts",
        "export class LeakedPrisma {}\n",
    );
    repo.write_file(
        ".venv/lib/python3.13/site-packages/fastapi.py",
        "class LeakedFastAPI:\n    pass\n",
    );
    repo.write_file(
        ".vendor_cache/internal_mirror.py",
        "def leaked_hidden_vendor():\n    pass\n",
    );

    let summary = repo
        .run_grafr(&["init", "--json"])
        .assert_success()
        .stdout_json();
    assert!(
        summary["index"]["external_symbols"].as_u64().unwrap_or(0) >= 8,
        "expected external symbols in index summary: {summary}"
    );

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
        "urn:grafr:ext:cargo:actix-web",
        "urn:grafr:ext:cargo:actix-web#Json",
        "urn:grafr:ext:cargo:sqlx",
        "urn:grafr:ext:cargo:sqlx#PgPool",
        "urn:grafr:ext:cargo:sqlx#query",
        "urn:grafr:ext:npm:@prisma/client",
        "urn:grafr:ext:npm:@prisma/client#PrismaClient",
        "urn:grafr:ext:npm:axios",
        "urn:grafr:ext:npm:axios#get",
        "urn:grafr:ext:pypi:fastapi",
        "urn:grafr:ext:pypi:fastapi#FastAPI",
        "urn:grafr:ext:pypi:fastapi#Depends",
        "urn:grafr:ext:pypi:sqlalchemy",
        "urn:grafr:ext:pypi:sqlalchemy#AsyncSession",
    ] {
        assert!(
            ext_iris.contains(expected_ext),
            "missing expected ExternalSymbol {expected_ext}; actual={ext_iris:?}"
        );
    }

    // Verify resolved type dependencies and external callable invocations
    let ext_edges_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:src/db.rs#fetch_order_row> gr:dependsOn <urn:grafr:ext:cargo:sqlx#PgPool> .
                    <urn:grafr:entity:src/db.rs#fetch_order_row> gr:calls <urn:grafr:ext:cargo:sqlx#query> .
                    <urn:grafr:entity:web/src/client.ts#syncRemoteOrders> gr:dependsOn <urn:grafr:ext:npm:@prisma/client#PrismaClient> .
                    <urn:grafr:entity:web/src/client.ts#syncRemoteOrders> gr:calls <urn:grafr:ext:npm:axios#get> .
                    <urn:grafr:entity:worker/app.py#build_session> gr:calls <urn:grafr:ext:pypi:fastapi#Depends> .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(ext_edges_ask["boolean"], true);

    // Ensure zero files or entities from `target/`, `node_modules/`, `.venv/`, or hidden `.vendor_cache/` were indexed.
    let modules = sparql_rows(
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
    for row in &modules {
        let p = &row["path"];
        assert!(
            !p.starts_with("target/")
                && !p.starts_with("node_modules/")
                && !p.starts_with(".venv/")
                && !p.starts_with(".vendor_cache/"),
            "vendor or build directory leaked into graph:actual: {p}"
        );
    }
}

#[test]
fn syntax_errors_in_wip_files_preserve_valid_sibling_entities_and_flag_module_has_parse_error() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "src/clean.rs",
        r#"pub fn clean_helper() -> bool {
    true
}
"#,
    );
    repo.write_file(
        "src/wip.rs",
        r#"pub fn healthy_before(x: i32) -> i32 {
    x + 1
}

pub fn mid_edit_broken( -> {{{

pub struct HealthyOrder {
    pub id: u64,
}

pub fn healthy_after(y: i32) -> i32 {
    y * 2
}
"#,
    );
    repo.write_file(
        "web/src/wip.ts",
        r#"export function validTsBefore(): string {
  return 'ok';
}

export function brokenTs( === {{{

export class ValidTsAfter {
  ping(): boolean {
    return true;
  }
}
"#,
    );
    repo.write_file(
        "worker/wip.py",
        r#"def valid_py_before() -> int:
    return 1


def broken_py( -> :::


def valid_py_after() -> int:
    return 2
"#,
    );

    let summary = repo
        .run_grafr(&["init", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(summary["index"]["parse_error_modules"], 3);

    // Affected WIP modules must carry `gr:hasParseError true` (xsd:boolean), while clean modules do not.
    let errored_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?mod WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?mod a gr:Module ;
                     gr:hasParseError true .
            }
        }
        "#,
    );
    let errored_mods: BTreeSet<String> =
        errored_rows.into_iter().map(|r| r["mod"].clone()).collect();
    assert!(errored_mods.contains("urn:grafr:entity:src/wip.rs"));
    assert!(errored_mods.contains("urn:grafr:entity:web/src/wip.ts"));
    assert!(errored_mods.contains("urn:grafr:entity:worker/wip.py"));
    assert!(
        !errored_mods.contains("urn:grafr:entity:src/clean.rs"),
        "clean module must not be flagged with gr:hasParseError true"
    );

    // Valid sibling Code Entities before AND after syntax errors must be preserved in `graph:actual`.
    let actual_entities = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?e WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?e a gr:CodeEntity .
            }
        }
        "#,
    );
    let entity_iris: BTreeSet<String> = actual_entities
        .into_iter()
        .map(|r| r["e"].clone())
        .collect();

    for expected_sibling in [
        "urn:grafr:entity:src/clean.rs#clean_helper",
        "urn:grafr:entity:src/wip.rs#healthy_before",
        "urn:grafr:entity:src/wip.rs#HealthyOrder",
        "urn:grafr:entity:src/wip.rs#healthy_after",
        "urn:grafr:entity:web/src/wip.ts#validTsBefore",
        "urn:grafr:entity:web/src/wip.ts#ValidTsAfter",
        "urn:grafr:entity:web/src/wip.ts#ValidTsAfter::ping",
        "urn:grafr:entity:worker/wip.py#valid_py_before",
        "urn:grafr:entity:worker/wip.py#valid_py_after",
    ] {
        assert!(
            entity_iris.contains(expected_sibling),
            "expected valid sibling entity {expected_sibling} to survive WIP syntax error; got={entity_iris:?}"
        );
    }
}

#[test]
fn tier2_materializes_architectural_roles_and_executes_custom_sparql_query_overrides() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "role-service"
version = "0.1.0"
edition = "2024"

[dependencies]
axum = "0.8"
sqlx = "0.8"
rdkafka = "0.37"
"#,
    );
    repo.write_file(
        "src/http.rs",
        r#"use axum::{routing::get, Json, Router};

pub async fn get_order() -> Json<String> {
    todo!()
}

pub fn build_router() -> Router {
    Router::new().route("/api/orders/:id", get(get_order))
}
"#,
    );
    repo.write_file(
        "src/repo.rs",
        r#"use sqlx::PgPool;

pub struct OrderRepository {
    pub pool: PgPool,
}

impl OrderRepository {
    pub async fn find_by_id(&self, id: i64) -> Option<String> {
        sqlx::query("SELECT payload FROM orders WHERE id = $1");
        let _ = id;
        None
    }
}
"#,
    );
    repo.write_file(
        "src/events.rs",
        r#"use rdkafka::producer::FutureProducer;

pub async fn publish_order_paid(producer: &FutureProducer, payload: &str) {
    producer.send(payload);
}
"#,
    );
    repo.write_file(
        "src/custom_ledger.rs",
        r#"pub struct InHouseJournal;

impl InHouseJournal {
    pub fn append_journal_frame(&self, bytes: &[u8]) {
        let _ = bytes;
    }
}
"#,
    );

    repo.write_file(
        "web/package.json",
        r#"{
  "name": "role-web",
  "dependencies": {
    "@prisma/client": "^6.0.0",
    "kafkajs": "^2.2.4"
  }
}
"#,
    );
    repo.write_file(
        "web/src/store.ts",
        r#"import { PrismaClient } from '@prisma/client';

export async function saveInvoiceRecord(prisma: PrismaClient): Promise<void> {
  await prisma.create();
}
"#,
    );
    repo.write_file(
        "web/src/bus.ts",
        r#"import { Kafka } from 'kafkajs';

export async function emitInvoiceIssued(): Promise<void> {
  const kafka = new Kafka();
  kafka.publish('invoices.issued');
}
"#,
    );

    repo.write_file(
        "worker/pyproject.toml",
        r#"[project]
name = "role-worker"
version = "0.1.0"
dependencies = [
    "fastapi>=0.115.0",
    "celery>=5.4.0",
]
"#,
    );
    repo.write_file(
        "worker/routes.py",
        r#"from fastapi import APIRouter

router = APIRouter()


@router.post("/api/orders")
def create_order_endpoint(payload: dict) -> dict:
    return payload
"#,
    );
    repo.write_file(
        "worker/tasks.py",
        r#"from celery import shared_task


@shared_task
def consume_order_paid(event: dict) -> None:
    pass
"#,
    );

    repo.run_grafr(&["init"]).assert_success();
    let ontology_before = repo.read_file(".grafr/ontology.ttl");

    // Add a custom `.grafr/queries/*.rq` SPARQL `INSERT` override for in-house role classification.
    repo.write_file(
        ".grafr/queries/custom_ledger_role.rq",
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
                        gr:qualifiedName "InHouseJournal::append_journal_frame" .
            }
        }
        "#,
    );

    repo.run_grafr(&["index"]).assert_success();
    assert_eq!(
        repo.read_file(".grafr/ontology.ttl"),
        ontology_before,
        "Tier-2 materialization must never mutate closed ontology.ttl"
    );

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
    for row in &role_rows {
        roles_by_entity
            .entry(row["entity"].clone())
            .or_default()
            .insert(row["role"].clone());
    }

    let assert_role = |entity_iri: &str, expected_role_local: &str| {
        let expected_iri = format!("https://grafr.dev/ontology/core#{expected_role_local}");
        let got = roles_by_entity.get(entity_iri).cloned().unwrap_or_default();
        assert!(
            got.contains(&expected_iri),
            "expected {entity_iri} to materialize gr:hasRole gr:{expected_role_local}; got={got:?}"
        );
    };

    assert_role("urn:grafr:entity:src/http.rs#get_order", "HttpHandler");
    assert_role(
        "urn:grafr:entity:worker/routes.py#create_order_endpoint",
        "HttpHandler",
    );
    assert_role("urn:grafr:entity:src/repo.rs#OrderRepository", "Repository");
    assert_role(
        "urn:grafr:entity:src/repo.rs#OrderRepository::find_by_id",
        "Repository",
    );
    assert_role(
        "urn:grafr:entity:web/src/store.ts#saveInvoiceRecord",
        "Repository",
    );
    assert_role(
        "urn:grafr:entity:src/events.rs#publish_order_paid",
        "EventPublisher",
    );
    assert_role(
        "urn:grafr:entity:web/src/bus.ts#emitInvoiceIssued",
        "EventPublisher",
    );
    assert_role(
        "urn:grafr:entity:worker/tasks.py#consume_order_paid",
        "EventConsumer",
    );
    assert_role(
        "urn:grafr:entity:src/custom_ledger.rs#InHouseJournal::append_journal_frame",
        "Repository",
    );

    // HTTP route endpoints must also carry `a gr:Endpoint`
    let endpoints_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:src/http.rs#get_order> a gr:Endpoint .
                    <urn:grafr:entity:worker/routes.py#create_order_endpoint> a gr:Endpoint .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(endpoints_ask["boolean"], true);
}

#[test]
fn tier2_materializes_cross_language_contract_links_for_http_routes_rpc_schemas_and_sql_tables() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[package]
name = "polyglot-contracts"
version = "0.1.0"
edition = "2024"

[dependencies]
axum = "0.8"
actix-web = "4.9"
sqlx = "0.8"
rdkafka = "0.37"
"#,
    );
    repo.write_file(
        "src/api.rs",
        r#"use actix_web::get;
use axum::{routing::get as axum_get, Router};

pub async fn get_order() -> String {
    "ok".to_string()
}

#[get("/api/accounts/{id}/summary")]
pub async fn account_summary() -> String {
    "summary".to_string()
}

pub async fn health_check() -> String {
    "healthy".to_string()
}

pub fn app_router() -> Router {
    Router::new()
        .route("/api/orders/:id", axum_get(get_order))
        .route("/api/health", axum_get(health_check))
}
"#,
    );
    repo.write_file(
        "src/store.rs",
        r#"pub async fn insert_order() {
    sqlx::query("INSERT INTO orders (id, status) VALUES ($1, $2)");
}
"#,
    );
    repo.write_file(
        "src/publisher.rs",
        r#"use rdkafka::producer::FutureProducer;

pub async fn publish_shipment_event(producer: &FutureProducer) {
    producer.send("events.shipment.dispatched");
}
"#,
    );

    repo.write_file(
        "web/package.json",
        r#"{
  "name": "polyglot-web",
  "dependencies": {
    "axios": "^1.7.0"
  }
}
"#,
    );
    repo.write_file(
        "web/src/api.ts",
        r#"import axios from 'axios';

export async function fetchOrder(id: string): Promise<Response> {
  return fetch(`/api/orders/${id}`);
}

export async function fetchBillingSummary(accountId: string): Promise<unknown> {
  return axios.get('/api/accounts/{accountId}/summary');
}
"#,
    );
    repo.write_file(
        "web/src/rpc.ts",
        r#"export async function invokeFulfillmentRpc(rpcClient: any, req: unknown): Promise<unknown> {
  return rpcClient.call('FulfillmentService.DispatchShipment', req);
}
"#,
    );

    repo.write_file(
        "worker/pyproject.toml",
        r#"[project]
name = "polyglot-worker"
version = "0.1.0"
dependencies = [
    "fastapi>=0.115.0",
]
"#,
    );
    repo.write_file(
        "worker/api.py",
        r#"from fastapi import APIRouter

router = APIRouter()


@router.get("/api/orders/{order_id}")
def read_order_status(order_id: str) -> dict:
    return {"id": order_id}
"#,
    );
    repo.write_file(
        "worker/rpc.py",
        r#"@rpc_method("FulfillmentService.DispatchShipment")
def handle_dispatch_shipment(req: dict) -> dict:
    return req
"#,
    );
    repo.write_file(
        "worker/consumer.py",
        r#"@subscriber("events.shipment.dispatched")
def on_shipment_dispatched(evt: dict) -> None:
    pass
"#,
    );
    repo.write_file(
        "worker/analytics.py",
        r#"def count_settled_orders(cursor) -> int:
    cursor.execute("SELECT COUNT(*) FROM orders WHERE status = 'paid'")
    return 0
"#,
    );

    repo.write_file(
        "db/schema.sql",
        r#"CREATE TABLE IF NOT EXISTS public.orders (
    id BIGINT PRIMARY KEY,
    status TEXT NOT NULL
);

CREATE TABLE audit_logs (
    id BIGINT PRIMARY KEY,
    detail TEXT
);
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    let links = sparql_rows(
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

    let link_set: BTreeSet<(String, String)> = links
        .into_iter()
        .map(|r| (r["src"].clone(), r["dst"].clone()))
        .collect();

    let assert_linked = |src: &str, dst: &str| {
        assert!(
            link_set.contains(&(src.to_string(), dst.to_string())),
            "expected ContractLink {src} gr:communicatesVia {dst}; actual={link_set:?}"
        );
    };

    // 1. HTTP route template Contract Links (`/api/orders/${id}` <-> `/api/orders/:id` & `/api/orders/{order_id}`)
    assert_linked(
        "urn:grafr:entity:web/src/api.ts#fetchOrder",
        "urn:grafr:entity:src/api.rs#get_order",
    );
    assert_linked(
        "urn:grafr:entity:web/src/api.ts#fetchOrder",
        "urn:grafr:entity:worker/api.py#read_order_status",
    );
    assert_linked(
        "urn:grafr:entity:web/src/api.ts#fetchBillingSummary",
        "urn:grafr:entity:src/api.rs#account_summary",
    );
    assert!(
        !link_set.contains(&(
            "urn:grafr:entity:web/src/api.ts#fetchOrder".to_string(),
            "urn:grafr:entity:src/api.rs#health_check".to_string(),
        )),
        "distinct HTTP routes must not cross-link"
    );

    // 2. RPC & event schema Contract Links
    assert_linked(
        "urn:grafr:entity:web/src/rpc.ts#invokeFulfillmentRpc",
        "urn:grafr:entity:worker/rpc.py#handle_dispatch_shipment",
    );
    assert_linked(
        "urn:grafr:entity:src/publisher.rs#publish_shipment_event",
        "urn:grafr:entity:worker/consumer.py#on_shipment_dispatched",
    );

    // 3. SQL table identifier Contract Links (`orders` DDL DataStore + cross-language writer -> reader)
    assert_linked(
        "urn:grafr:entity:src/store.rs#insert_order",
        "urn:grafr:entity:db/schema.sql#orders",
    );
    assert_linked(
        "urn:grafr:entity:worker/analytics.py#count_settled_orders",
        "urn:grafr:entity:db/schema.sql#orders",
    );
    assert_linked(
        "urn:grafr:entity:src/store.rs#insert_order",
        "urn:grafr:entity:worker/analytics.py#count_settled_orders",
    );
    assert!(
        !link_set.contains(&(
            "urn:grafr:entity:src/store.rs#insert_order".to_string(),
            "urn:grafr:entity:db/schema.sql#audit_logs".to_string(),
        )),
        "unrelated SQL tables must not cross-link"
    );
}

#[test]
fn compiled_scm_queries_custom_scm_role_overrides_and_overload_trait_disambiguation() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"overloads-scm\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "package.json",
        "{\n  \"name\": \"overloads-web\",\n  \"version\": \"0.1.0\"\n}\n",
    );
    repo.write_file(
        "src/lib.rs",
        r#"pub struct Order {
    pub id: u64,
}

pub struct Draft {
    pub label: String,
}

pub struct Invoice {
    pub summary: String,
}

impl From<Order> for Invoice {
    fn from(order: Order) -> Self {
        Self {
            summary: format!("order-{}", order.id),
        }
    }
}

impl From<Draft> for Invoice {
    fn from(draft: Draft) -> Self {
        Self {
            summary: draft.label,
        }
    }
}

pub fn publish_invoice_event(inv: &Invoice) -> usize {
    inv.summary.len()
}

pub fn store_invoice_record(inv: &Invoice) -> usize {
    inv.summary.len()
}
"#,
    );
    repo.write_file(
        "web/src/billing.ts",
        r#"export function helperNormalize(raw: string): string {
    return raw.trim();
}

export class BillingClient {
    charge(amount: number): string;
    charge(amount: string): string;
    charge(amount: number | string): string {
        return helperNormalize(String(amount));
    }
}
"#,
    );
    repo.write_file(
        "worker/events.py",
        r#"def emit_audit(name: str) -> str:
    return name
"#,
    );

    // Custom `.grafr/queries/rust.scm` attaches Tier-2 roles via `@role.*` captures.
    repo.write_file(
        ".grafr/queries/rust.scm",
        r#"
(function_item
  name: (identifier) @fn_name
  (#match? @fn_name "^publish_")) @role.event_publisher

(function_item
  name: (identifier) @fn_name
  (#match? @fn_name "^store_")) @role.repository
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    // 1. Both Rust `impl From<Order> for Invoice` and `impl From<Draft> for Invoice` survive
    // with distinct parameter-disambiguated CodeEntity IRIs.
    let rust_from_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?ent WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?ent a gr:Callable .
                FILTER(STRSTARTS(STR(?ent), "urn:grafr:entity:src/lib.rs#Invoice::from%28"))
            }
        }
        ORDER BY ?ent
        "#,
    );
    let rust_from_iris: Vec<&str> = rust_from_rows.iter().map(|r| r["ent"].as_str()).collect();
    assert_eq!(
        rust_from_iris.len(),
        2,
        "expected both `impl From<Order>` and `impl From<Draft>` to mint distinct IRIs, got {rust_from_iris:?}"
    );
    assert!(
        rust_from_iris.iter().any(|iri| iri.contains("Order"))
            && rust_from_iris.iter().any(|iri| iri.contains("Draft")),
        "expected parameter disambiguators Order and Draft in IRIs: {rust_from_iris:?}"
    );

    // 2. TypeScript class method overloads preserve all overload IRIs AND keep the concrete
    // implementation's resolved outbound `gr:calls` relation to `helperNormalize`!
    let ts_overload_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?ent WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?ent a gr:Callable .
                FILTER(STRSTARTS(STR(?ent), "urn:grafr:entity:web/src/billing.ts#BillingClient::charge%28"))
            }
        }
        ORDER BY ?ent
        "#,
    );
    assert_eq!(
        ts_overload_rows.len(),
        3,
        "expected 2 overload signatures + 1 concrete impl for BillingClient::charge, got {ts_overload_rows:?}"
    );

    let ts_calls_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?caller WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?caller gr:calls <urn:grafr:entity:web/src/billing.ts#helperNormalize> .
            }
        }
        "#,
    );
    assert!(
        ts_calls_rows
            .iter()
            .any(|r| r["caller"].contains("BillingClient::charge%28")),
        "expected concrete overloaded TS method implementation to preserve gr:calls -> helperNormalize, got {ts_calls_rows:?}"
    );

    // 3. Custom `.grafr/queries/rust.scm` `@role.event_publisher` & `@role.repository` attach Tier-2 roles.
    let role_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?ent ?role WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?ent gr:hasRole ?role .
            }
        }
        ORDER BY ?ent ?role
        "#,
    );
    assert!(
        role_rows.iter().any(|r| {
            r["ent"] == "urn:grafr:entity:src/lib.rs#publish_invoice_event"
                && r["role"] == "https://grafr.dev/ontology/core#EventPublisher"
        }),
        "expected custom rust.scm @role.event_publisher on publish_invoice_event, got {role_rows:?}"
    );
    assert!(
        role_rows.iter().any(|r| {
            r["ent"] == "urn:grafr:entity:src/lib.rs#store_invoice_record"
                && r["role"] == "https://grafr.dev/ontology/core#Repository"
        }),
        "expected custom rust.scm @role.repository on store_invoice_record, got {role_rows:?}"
    );
}

#[test]
fn bundled_scm_capture_parity_extracts_all_captured_rust_ts_js_and_python_constructs() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"scm-parity\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/sub.rs", "pub fn sub_fn() -> bool {\n    true\n}\n");
    repo.write_file(
        "src/lib.rs",
        r#"pub mod sub;
use crate::sub::sub_fn;

pub struct OrderItem {
    pub id: u64,
}

pub enum ItemStatus {
    Pending,
    Shipped,
}

pub trait Chargeable {
    fn amount_cents(&self) -> i64;
    fn is_positive(&self) -> bool {
        self.amount_cents() > 0
    }
}

pub type OrderId = u64;

impl Chargeable for OrderItem {
    fn amount_cents(&self) -> i64 {
        100
    }
}

pub mod nested {
    pub fn inner_helper() -> bool {
        true
    }
}

pub fn run_parity() -> bool {
    sub_fn()
}
"#,
    );

    repo.write_file(
        "web/package.json",
        "{\n  \"name\": \"scm-web\",\n  \"version\": \"0.1.0\"\n}\n",
    );
    repo.write_file(
        "web/src/helpers.ts",
        "export function sharedHelper(): number {\n  return 1;\n}\n",
    );
    repo.write_file(
        "web/src/parity.ts",
        r#"import { sharedHelper } from './helpers';
export { sharedHelper as reexportedHelper } from './helpers';

export interface ParitySpec {
  id: string;
}

export type ParityAlias = string | number;

export enum ParityMode {
  Fast,
  Safe,
}

export function declaredSignature(x: number): number;
export function declaredSignature(x: number | string): number {
  return Number(x);
}

export function* genSequence(): Generator<number> {
  yield sharedHelper();
}

export class ParityClient {
  ping(): boolean {
    return true;
  }
}

export const arrowHelper = (): number => sharedHelper();
"#,
    );
    repo.write_file(
        "web/src/legacy.js",
        r#"import { sharedHelper } from './helpers';

export class JsRunner {
  run() {
    return sharedHelper();
  }
}

export function* jsGen() {
  yield 1;
}

export var legacyArrow = () => 42;
"#,
    );

    repo.write_file(
        "worker/pyproject.toml",
        "[project]\nname = \"scm-worker\"\nversion = \"0.1.0\"\ndependencies = []\n",
    );
    repo.write_file("worker/util.py", "def util_step() -> int:\n    return 1\n");
    repo.write_file(
        "worker/parity.py",
        r#"import math
from .util import util_step


def identity_dec(fn):
    return fn


class PyService:
    @identity_dec
    def execute(self) -> int:
        return util_step()
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    let entity_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?ent WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?ent a gr:CodeEntity .
            }
        }
        "#,
    );
    let entities: BTreeSet<String> = entity_rows.into_iter().map(|r| r["ent"].clone()).collect();

    for expected in [
        "urn:grafr:entity:src/lib.rs#OrderItem",
        "urn:grafr:entity:src/lib.rs#ItemStatus",
        "urn:grafr:entity:src/lib.rs#Chargeable",
        "urn:grafr:entity:src/lib.rs#Chargeable::amount_cents",
        "urn:grafr:entity:src/lib.rs#Chargeable::is_positive",
        "urn:grafr:entity:src/lib.rs#OrderId",
        "urn:grafr:entity:src/lib.rs#OrderItem::amount_cents",
        "urn:grafr:entity:src/lib.rs#nested::inner_helper",
        "urn:grafr:entity:src/lib.rs#run_parity",
        "urn:grafr:entity:web/src/parity.ts#ParitySpec",
        "urn:grafr:entity:web/src/parity.ts#ParityAlias",
        "urn:grafr:entity:web/src/parity.ts#ParityMode",
        "urn:grafr:entity:web/src/parity.ts#declaredSignature%28number%7Cstring%29",
        "urn:grafr:entity:web/src/parity.ts#genSequence",
        "urn:grafr:entity:web/src/parity.ts#ParityClient",
        "urn:grafr:entity:web/src/parity.ts#ParityClient::ping",
        "urn:grafr:entity:web/src/parity.ts#arrowHelper",
        "urn:grafr:entity:web/src/legacy.js#JsRunner",
        "urn:grafr:entity:web/src/legacy.js#JsRunner::run",
        "urn:grafr:entity:web/src/legacy.js#jsGen",
        "urn:grafr:entity:web/src/legacy.js#legacyArrow",
        "urn:grafr:entity:worker/parity.py#PyService",
        "urn:grafr:entity:worker/parity.py#PyService::execute",
    ] {
        assert!(
            entities.contains(expected),
            "missing expected bundled .scm extracted entity {expected}; entities={entities:?}"
        );
    }

    let parity_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:src/lib.rs> gr:dependsOn <urn:grafr:entity:src/sub.rs> .
                    <urn:grafr:entity:src/lib.rs#run_parity> gr:calls <urn:grafr:entity:src/sub.rs#sub_fn> .
                    <urn:grafr:entity:web/src/parity.ts> gr:dependsOn <urn:grafr:entity:web/src/helpers.ts> .
                    <urn:grafr:entity:web/src/parity.ts#genSequence> gr:calls <urn:grafr:entity:web/src/helpers.ts#sharedHelper> .
                    <urn:grafr:entity:web/src/parity.ts#arrowHelper> gr:calls <urn:grafr:entity:web/src/helpers.ts#sharedHelper> .
                    <urn:grafr:entity:web/src/legacy.js#JsRunner::run> gr:calls <urn:grafr:entity:web/src/helpers.ts#sharedHelper> .
                    <urn:grafr:entity:worker/parity.py> gr:dependsOn <urn:grafr:entity:worker/util.py> .
                    <urn:grafr:entity:worker/parity.py#PyService::execute> gr:calls <urn:grafr:entity:worker/util.py#util_step> .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(parity_ask["boolean"], true);
}

#[test]
fn cargo_workspace_internal_crates_excluded_from_external_symbols_and_typedef_never_emits_calls() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        r#"[workspace]
members = ["crates/*"]

[workspace.dependencies]
ws-core = { path = "crates/ws-core" }
ws-shared = { path = "crates/ws-shared" }
serde = "1.0"
"#,
    );
    repo.write_file(
        "crates/ws-core/Cargo.toml",
        r#"[package]
name = "ws-core"
version = "0.1.0"
edition = "2024"

[dependencies]
serde.workspace = true
"#,
    );
    repo.write_file(
        "crates/ws-core/src/lib.rs",
        r#"use serde::Serialize;

#[derive(Serialize)]
pub struct CoreRecord {
    pub id: String,
}

pub fn core_helper() -> bool {
    true
}
"#,
    );
    repo.write_file(
        "crates/ws-api/Cargo.toml",
        r#"[package]
name = "ws-api"
version = "0.1.0"
edition = "2024"

[dependencies]
ws-core.workspace = true
ws-shared.workspace = true
serde.workspace = true
sqlx = "0.8"
"#,
    );
    repo.write_file(
        "crates/ws-api/src/lib.rs",
        r#"use sqlx::PgPool;
use ws_core::{CoreRecord, core_helper};
use ws_shared::missing_subpath;

pub struct ApiRepository {
    pub pool: PgPool,
    pub record: CoreRecord,
    pub ext_pool: sqlx::PgPool,
}

pub fn handle_api() -> bool {
    let _ = missing_subpath;
    core_helper()
}
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    let ext_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?ext ?pkg WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?ext a gr:ExternalSymbol ;
                     gr:packageName ?pkg .
            }
        }
        "#,
    );
    let pkgs: BTreeSet<String> = ext_rows.iter().map(|r| r["pkg"].clone()).collect();
    assert!(
        !pkgs.contains("ws-core")
            && !pkgs.contains("ws_core")
            && !pkgs.contains("ws-shared")
            && !pkgs.contains("ws_shared"),
        "internal workspace crates must never be minted as ExternalSymbols; got pkgs={pkgs:?}"
    );
    assert!(pkgs.contains("serde") && pkgs.contains("sqlx"));

    // Verify no `dependsOn` from `crates/ws-api/Cargo.toml` points to internal Cargo ExternalSymbols,
    // while in-repo cross-crate dependencies & calls resolve cleanly.
    let ws_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:crates/ws-api/src/lib.rs> gr:dependsOn <urn:grafr:entity:crates/ws-core/src/lib.rs> .
                    <urn:grafr:entity:crates/ws-api/src/lib.rs#handle_api> gr:calls <urn:grafr:entity:crates/ws-core/src/lib.rs#core_helper> .
                    <urn:grafr:entity:crates/ws-api/src/lib.rs#ApiRepository> gr:dependsOn <urn:grafr:ext:cargo:sqlx#PgPool> .
                    <urn:grafr:entity:crates/ws-api/src/lib.rs#ApiRepository> gr:dependsOn <urn:grafr:entity:crates/ws-core/src/lib.rs#CoreRecord> .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(ws_ask["boolean"], true);

    // `gr:calls` has `rdfs:domain gr:Callable`: TypeDefinitions, Modules, and DataStores must NEVER emit `gr:calls`!
    let bad_calls_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?src ?dst WHERE {
            GRAPH <urn:grafr:graph:actual> {
                {
                    ?src gr:calls ?dst .
                } UNION {
                    ?rel a gr:StructuralRelation ;
                         gr:relationKind "calls" ;
                         gr:relationSource ?src ;
                         gr:relationTarget ?dst .
                }
                FILTER NOT EXISTS { ?src a gr:Callable . }
            }
        }
        "#,
    );
    assert!(
        bad_calls_rows.is_empty(),
        "non-Callable entities must never emit gr:calls (ontology domain violation): {bad_calls_rows:?}"
    );
}

#[test]
fn python_overload_preserves_concrete_implementation_and_body_calls() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "worker/pyproject.toml",
        "[project]\nname = \"py-overload\"\nversion = \"0.1.0\"\ndependencies = []\n",
    );
    repo.write_file(
        "worker/parser.py",
        r#"from typing import overload
import typing


def normalize_token(raw: str) -> str:
    return raw.strip()


@overload
def parse_value(val: int) -> int: ...


@typing.overload
def parse_value(val: str) -> str: ...


def parse_value(val: int | str) -> int | str:
    return normalize_token(str(val))


class RecordCodec:
    @overload
    def encode(self, item: int) -> str: ...

    @overload
    def encode(self, item: str) -> str: ...

    def encode(self, item: int | str) -> str:
        return normalize_token(str(item))
"#,
    );
    repo.write_file(
        "worker/stubs_only.py",
        r#"from typing import overload


@overload
def stub_only(val: int) -> int: ...


@overload
def stub_only(val: str) -> str: ...
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    let parser_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:worker/parser.py#parse_value> a gr:Callable ;
                        gr:calls <urn:grafr:entity:worker/parser.py#normalize_token> .
                    <urn:grafr:entity:worker/parser.py#RecordCodec::encode> a gr:Callable ;
                        gr:calls <urn:grafr:entity:worker/parser.py#normalize_token> .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(
        parser_ask["boolean"], true,
        "concrete Python @overload implementations must preserve their calls and canonical IRIs"
    );

    let initial_meta = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?sig ?body WHERE {
            GRAPH <urn:grafr:graph:actual> {
                <urn:grafr:entity:worker/parser.py#parse_value> gr:signature ?sig ;
                    gr:bodyDigest ?body .
            }
        }
        "#,
    );
    assert_eq!(initial_meta.len(), 1);
    assert!(
        initial_meta[0]["sig"].contains("int | str"),
        "expected concrete implementation signature rather than @overload stub, got {}",
        initial_meta[0]["sig"]
    );
    let initial_body = initial_meta[0]["body"].clone();

    // Edit concrete body and verify `bodyDigest` updates (proving concrete body is tracked, not `...` stub).
    repo.write_file(
        "worker/parser.py",
        r#"from typing import overload
import typing


def normalize_token(raw: str) -> str:
    return raw.strip()


@overload
def parse_value(val: int) -> int: ...


@typing.overload
def parse_value(val: str) -> str: ...


def parse_value(val: int | str) -> int | str:
    return normalize_token(str(val)).upper()


class RecordCodec:
    @overload
    def encode(self, item: int) -> str: ...

    @overload
    def encode(self, item: str) -> str: ...

    def encode(self, item: int | str) -> str:
        return normalize_token(str(item))
"#,
    );
    repo.run_grafr(&["index"]).assert_success();
    let updated_meta = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?body WHERE {
            GRAPH <urn:grafr:graph:actual> {
                <urn:grafr:entity:worker/parser.py#parse_value> gr:bodyDigest ?body .
            }
        }
        "#,
    );
    assert_ne!(updated_meta[0]["body"], initial_body);

    // When only `@overload` stubs exist (no concrete impl), distinct overloads are disambiguated.
    let stub_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?ent WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?ent a gr:Callable .
                FILTER(STRSTARTS(STR(?ent), "urn:grafr:entity:worker/stubs_only.py#stub_only%28"))
            }
        }
        "#,
    );
    assert_eq!(stub_rows.len(), 2);
}

#[test]
fn sql_custom_scm_binds_to_exact_statement_span_and_extracts_dml_queries() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "db/schema.sql",
        r#"CREATE TABLE users (
    id BIGINT PRIMARY KEY,
    email TEXT NOT NULL
);

CREATE TABLE orders (
    id BIGINT PRIMARY KEY,
    user_id BIGINT NOT NULL
);
"#,
    );
    repo.write_file(
        "db/queries.sql",
        r#"SELECT id, user_id FROM orders WHERE user_id = 1;

INSERT INTO orders (id, user_id) VALUES (1, 2);

UPDATE users SET email = 'updated@example.com' WHERE id = 1;
"#,
    );
    repo.write_file(
        "worker/reader.py",
        r#"def read_users(cur):
    cur.execute("SELECT id, email FROM users")
"#,
    );
    repo.write_file(
        ".grafr/queries/sql.scm",
        r#"
(create_table
  (object_reference name: (identifier) @tbl)
  (#eq? @tbl "orders")) @role.repository
"#,
    );

    repo.run_grafr(&["init"]).assert_success();

    // 1. Custom `sql.scm` must bind `@role.repository` strictly to `orders` (2nd statement), NOT `users` (1st)!
    let sql_role_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:db/schema.sql#orders> a gr:DataStore ;
                        gr:hasRole gr:Repository .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(sql_role_ask["boolean"], true);

    let users_role_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:db/schema.sql#users> gr:hasRole gr:Repository .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(
        users_role_ask["boolean"], false,
        "custom sql.scm targeting `orders` must not bleed onto `users` due to coarse file spans"
    );

    // 2. Standalone DML `.sql` queries become `Callable` entities with `sql:<table>` contracts
    // and cross-language `gr:communicatesVia` links to DDL `DataStore`s and app readers.
    let dml_links_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            ASK {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:db/queries.sql#select_orders> a gr:Callable ;
                        gr:contractKey "sql:orders" ;
                        gr:communicatesVia <urn:grafr:entity:db/schema.sql#orders> .
                    <urn:grafr:entity:db/queries.sql#insert_orders> a gr:Callable ;
                        gr:contractKey "sql:orders" ;
                        gr:communicatesVia <urn:grafr:entity:db/schema.sql#orders> .
                    <urn:grafr:entity:db/queries.sql#update_users> a gr:Callable ;
                        gr:contractKey "sql:users" ;
                        gr:communicatesVia <urn:grafr:entity:db/schema.sql#users> ;
                        gr:communicatesVia <urn:grafr:entity:worker/reader.py#read_users> .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(dml_links_ask["boolean"], true);
}

#[test]
fn extracts_line_spans_and_doc_summaries_without_affecting_interface_fingerprint() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    let long_suffix = "é".repeat(310);
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"doc-summary-test\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/billing.rs",
        format!(
            "//! Billing module handling invoices and card charges.\n\
             \n\
             /// Issues a charge against the customer payment method.\n\
             ///\n\
             /// Second paragraph ignored.\n\
             /// # Arguments\n\
             /// * `amount_cents` - Amount in minor units.\n\
             #[allow(dead_code)]\n\
             pub fn charge_card(amount_cents: i64) -> bool {{\n\
                 amount_cents > 0\n\
             }}\n\
             \n\
             /**\n\
              * Represents a finalized invoice record.\n\
              * @see charge_card\n\
              */\n\
             pub struct Invoice {{\n\
                 pub id: u64,\n\
             }}\n\
             \n\
             /// Detached comment that must not attach.\n\
             \n\
             pub fn unannotated() {{}}\n\
             \n\
             /// Prefix {long_suffix}\n\
             pub fn long_doc() {{}}\n"
        ),
    );
    repo.write_file(
        "web/src/orders.ts",
        "/** Orders API helpers for customer checkout. */\n\
         \n\
         /**\n\
          * Computes the total with tax applied.\n\
          *\n\
          * Extra detail omitted.\n\
          * @param cents Subtotal in cents.\n\
          */\n\
         export function computeTotal(cents: number): number {\n\
           return cents;\n\
         }\n\
         \n\
         /** Formats a receipt label. */\n\
         export const formatReceipt = (id: string): string => {\n\
           return id;\n\
         };\n",
    );
    repo.write_file(
        "worker/processor.py",
        r#""""Background payment settlement worker.

Internal details omitted.
"""

# Comment fallback should lose to docstring.
def settle_batch(batch_id: str) -> bool:
    """Settles pending invoices for a batch.

    Args:
        batch_id: Batch identifier.
    """
    return len(batch_id) > 0

# Normalizes an ISO currency code.
@staticmethod
def normalize_code(code: str) -> str:
    return code.upper()
"#,
    );
    repo.write_file(
        "db/schema.sql",
        "-- Core billing schema definitions.\n\
         -- Stores customer orders.\n\
         CREATE TABLE orders (\n\
             id BIGINT PRIMARY KEY,\n\
             total_cents BIGINT NOT NULL\n\
         );\n\
         \n\
         -- Fetches all pending orders.\n\
         SELECT id FROM orders;\n",
    );

    repo.run_grafr(&["init"]).assert_success();

    // Ontology must declare `gr:startLine`, `gr:endLine` (`xsd:integer`), and `gr:docSummary` (`xsd:string`).
    let ont_props_ok = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            PREFIX owl: <http://www.w3.org/2002/07/owl#>
            PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
            PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
            ASK {
                GRAPH <urn:grafr:graph:ontology> {
                    gr:startLine a owl:DatatypeProperty ; rdfs:range xsd:integer .
                    gr:endLine a owl:DatatypeProperty ; rdfs:range xsd:integer .
                    gr:docSummary a owl:DatatypeProperty ; rdfs:range xsd:string .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(ont_props_ok["boolean"], true);

    let meta_rows = sparql_rows(
        repo,
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        SELECT ?entity ?start ?end ?doc ?fp WHERE {
            GRAPH <urn:grafr:graph:actual> {
                ?entity gr:startLine ?start ;
                        gr:endLine ?end ;
                        gr:interfaceFingerprint ?fp .
                OPTIONAL { ?entity gr:docSummary ?doc . }
            }
        }
        "#,
    );
    let by_iri: BTreeMap<String, BTreeMap<String, String>> = meta_rows
        .into_iter()
        .map(|row| (row["entity"].clone(), row))
        .collect();

    // Rust module & entities
    let rust_mod = &by_iri["urn:grafr:entity:src/billing.rs"];
    assert_eq!(rust_mod["start"], "1");
    assert_eq!(rust_mod["end"], "26");
    assert_eq!(
        rust_mod.get("doc").map(String::as_str),
        Some("Billing module handling invoices and card charges.")
    );

    let charge = &by_iri["urn:grafr:entity:src/billing.rs#charge_card"];
    assert_eq!(charge["start"], "9");
    assert_eq!(charge["end"], "11");
    assert_eq!(
        charge.get("doc").map(String::as_str),
        Some("Issues a charge against the customer payment method.")
    );
    let initial_charge_fp = charge["fp"].clone();

    let invoice = &by_iri["urn:grafr:entity:src/billing.rs#Invoice"];
    assert_eq!(invoice["start"], "17");
    assert_eq!(invoice["end"], "19");
    assert_eq!(
        invoice.get("doc").map(String::as_str),
        Some("Represents a finalized invoice record.")
    );

    let unannotated = &by_iri["urn:grafr:entity:src/billing.rs#unannotated"];
    assert_eq!(unannotated["start"], "23");
    assert_eq!(unannotated["end"], "23");
    assert!(
        !unannotated.contains_key("doc"),
        "detached doc comment separated by blank line must not attach"
    );

    let long_doc = &by_iri["urn:grafr:entity:src/billing.rs#long_doc"];
    let long_summary = long_doc
        .get("doc")
        .expect("long_doc should have truncated docSummary");
    assert!(long_summary.chars().count() <= 280);
    assert!(long_summary.ends_with('…'));

    // TypeScript module & entities
    let ts_mod = &by_iri["urn:grafr:entity:web/src/orders.ts"];
    assert_eq!(ts_mod["start"], "1");
    assert_eq!(
        ts_mod.get("doc").map(String::as_str),
        Some("Orders API helpers for customer checkout.")
    );

    let compute_total = &by_iri["urn:grafr:entity:web/src/orders.ts#computeTotal"];
    assert_eq!(compute_total["start"], "9");
    assert_eq!(compute_total["end"], "11");
    assert_eq!(
        compute_total.get("doc").map(String::as_str),
        Some("Computes the total with tax applied.")
    );

    let format_receipt = &by_iri["urn:grafr:entity:web/src/orders.ts#formatReceipt"];
    assert_eq!(format_receipt["start"], "14");
    assert_eq!(format_receipt["end"], "16");
    assert_eq!(
        format_receipt.get("doc").map(String::as_str),
        Some("Formats a receipt label.")
    );

    // Python module & entities
    let py_mod = &by_iri["urn:grafr:entity:worker/processor.py"];
    assert_eq!(py_mod["start"], "1");
    assert_eq!(
        py_mod.get("doc").map(String::as_str),
        Some("Background payment settlement worker.")
    );

    let settle_batch = &by_iri["urn:grafr:entity:worker/processor.py#settle_batch"];
    assert_eq!(settle_batch["start"], "7");
    assert_eq!(
        settle_batch.get("doc").map(String::as_str),
        Some("Settles pending invoices for a batch.")
    );

    let normalize_code = &by_iri["urn:grafr:entity:worker/processor.py#normalize_code"];
    assert_eq!(normalize_code["start"], "16");
    assert_eq!(normalize_code["end"], "18");
    assert_eq!(
        normalize_code.get("doc").map(String::as_str),
        Some("Normalizes an ISO currency code.")
    );

    // SQL module & entities
    let sql_mod = &by_iri["urn:grafr:entity:db/schema.sql"];
    assert_eq!(sql_mod["start"], "1");
    assert_eq!(
        sql_mod.get("doc").map(String::as_str),
        Some("Core billing schema definitions. Stores customer orders.")
    );

    let orders_tbl = &by_iri["urn:grafr:entity:db/schema.sql#orders"];
    assert_eq!(orders_tbl["start"], "3");
    assert_eq!(orders_tbl["end"], "6");
    assert_eq!(
        orders_tbl.get("doc").map(String::as_str),
        Some("Core billing schema definitions. Stores customer orders.")
    );

    let select_orders = &by_iri["urn:grafr:entity:db/schema.sql#select_orders"];
    assert_eq!(select_orders["start"], "9");
    assert_eq!(select_orders["end"], "9");
    assert_eq!(
        select_orders.get("doc").map(String::as_str),
        Some("Fetches all pending orders.")
    );

    // Confirm `gr:startLine` / `gr:endLine` literals use `xsd:integer`.
    let typed_lines = repo
        .run_grafr(&[
            "query",
            "--json",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?start ?end WHERE {
                GRAPH <urn:grafr:graph:actual> {
                    <urn:grafr:entity:src/billing.rs#charge_card> gr:startLine ?start ;
                                                                  gr:endLine ?end .
                }
            }
            "#,
        ])
        .assert_success()
        .stdout_json();
    let line_row = &typed_lines["results"]["bindings"][0];
    assert_eq!(
        line_row["start"]["datatype"],
        "http://www.w3.org/2001/XMLSchema#integer"
    );
    assert_eq!(
        line_row["end"]["datatype"],
        "http://www.w3.org/2001/XMLSchema#integer"
    );

    // Bind `charge_card` to a curated SemanticBinding and verify editing doc comments + inserting
    // blank lines updates line spans & docSummary WITHOUT changing interfaceFingerprint or causing drift.
    let charge_iri = "urn:grafr:entity:src/billing.rs#charge_card";
    let binding_iri =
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
                        gr:interfaceFingerprint "{initial_charge_fp}" ;
                        gr:curationState "curated" ;
                        gr:driftState "verified" .
                    <{charge_iri}> gr:implementsConcept <urn:grafr:concept:billing> .
                }}
            }}
            "#,
            binding_iri.as_str()
        ),
    ])
    .assert_success();
    repo.git_commit_all("chore: anchor charge_card curated binding");
    let baseline_trig = repo.read_file(".grafr/semantic/src.trig");

    repo.write_file(
        "src/billing.rs",
        r#"//! Updated billing module narrative.


/// Updated description for charging customer cards.
#[allow(dead_code)]
pub fn charge_card(amount_cents: i64) -> bool {
    amount_cents > 0
}
"#,
    );
    repo.run_grafr(&["index"]).assert_success();

    let after_rows = sparql_rows(
        repo,
        &format!(
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            SELECT ?start ?end ?doc ?fp ?drift WHERE {{
                GRAPH <urn:grafr:graph:actual> {{
                    <{charge_iri}> gr:startLine ?start ;
                                   gr:endLine ?end ;
                                   gr:docSummary ?doc ;
                                   gr:interfaceFingerprint ?fp .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <{}> gr:driftState ?drift .
                }}
            }}
            "#,
            binding_iri.as_str()
        ),
    );
    assert_eq!(after_rows.len(), 1);
    assert_eq!(after_rows[0]["start"], "6");
    assert_eq!(after_rows[0]["end"], "8");
    assert_eq!(
        after_rows[0]["doc"],
        "Updated description for charging customer cards."
    );
    assert_eq!(
        after_rows[0]["fp"], initial_charge_fp,
        "editing doc comments and inserting blank lines must never alter gr:interfaceFingerprint"
    );
    assert_eq!(
        after_rows[0]["drift"], "verified",
        "editing doc comments and inserting blank lines must never trigger SemanticDrift"
    );
    repo.git(&["diff", "--exit-code", ".grafr/semantic"])
        .assert_success();
    assert_eq!(repo.read_file(".grafr/semantic/src.trig"), baseline_trig);
}
