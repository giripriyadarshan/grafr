use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};
use grafr_test_support::{TestWorkspace, WorktreeHandle};
use oxrdf::{GraphName, NamedOrBlankNode, Term};
use oxttl::TriGParser;
use rmcp::{
    ServiceExt,
    model::{CallToolRequestParams, CallToolResult, ContentBlock, JsonObject},
    transport::TokioChildProcess,
};

fn ask_actual(repo: &WorktreeHandle, where_clause: &str) -> bool {
    let query = format!(
        "PREFIX gr: <https://grafr.dev/ontology/core#>\nPREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\nASK {{ GRAPH <urn:grafr:graph:actual> {{ {where_clause} }} }}"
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

fn assert_zero_blank_nodes_in_trig(path_label: &str, raw: &str) {
    assert!(
        !raw.contains("_:"),
        "{path_label} must not contain anonymous blank identifier syntax '_:'"
    );
    assert!(
        !raw.contains('['),
        "{path_label} must not contain anonymous '[' blank property list syntax"
    );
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
    }
}

fn extract_inline_snapshot_json(html: &str) -> serde_json::Value {
    let marker = "window.__GRAFR_STATIC_SNAPSHOT__ = ";
    let start = html
        .find(marker)
        .expect("embedded snapshot script must exist in HTML")
        + marker.len();
    let end = html[start..]
        .find(";</script>")
        .expect("embedded snapshot script must terminate with ;</script>");
    serde_json::from_str(&html[start..start + end])
        .unwrap_or_else(|e| panic!("embedded __GRAFR_STATIC_SNAPSHOT__ must be valid JSON ({e})"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v03_polyglot_enterprise_end_to_end() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    let host_root = repo.path().to_string_lossy().into_owned();
    let canonical_root = fs::canonicalize(repo.path())
        .expect("canonicalize repo root")
        .to_string_lossy()
        .into_owned();

    // 1. TypeScript frontend
    repo.write_file(
        "frontend/package.json",
        r#"{"name":"enterprise-web","version":"1.0.0","dependencies":{"axios":"^1.7.0"}}"#,
    );
    repo.write_file(
        "frontend/src/ordersClient.ts",
        concat!(
            "/** Submits a new enterprise order over HTTP. */\n",
            "export async function submitOrder(payload: string): Promise<Response> {\n",
            "  const _secretBody = \"SECRET_POLYGLOT_BODY_TS_9911\";\n",
            "  return fetch('/api/v1/orders', { method: 'POST', body: payload || _secretBody });\n",
            "}\n",
        ),
    );

    // 2. OpenAPI contract
    repo.write_file(
        "specs/orders.openapi.yaml",
        concat!(
            "openapi: 3.0.3\n",
            "info:\n",
            "  title: Enterprise Orders API\n",
            "  version: 1.0.0\n",
            "paths:\n",
            "  /api/v1/orders:\n",
            "    post:\n",
            "      operationId: createOrder\n",
            "      responses:\n",
            "        '201':\n",
            "          description: Created\n",
        ),
    );

    // 3. Go gateway + Go test (`gr:verifies`)
    repo.write_file(
        "gateway/go.mod",
        "module example.com/gateway\n\ngo 1.22\n\nrequire (\n\tgithub.com/go-chi/chi/v5 v5.1.0\n\tgoogle.golang.org/grpc v1.65.0\n)\n",
    );
    repo.write_file(
        "gateway/handler.go",
        concat!(
            "package gateway\n\n",
            "import (\n",
            "\t\"context\"\n",
            "\t\"net/http\"\n\n",
            "\t\"github.com/go-chi/chi/v5\"\n",
            "\t\"google.golang.org/grpc\"\n",
            ")\n\n",
            "type OrderHandler struct{\n",
            "\tgrpcConn *grpc.ClientConn\n",
            "}\n\n",
            "func RegisterRoutes(r chi.Router, h *OrderHandler) http.Handler {\n",
            "    r.Post(\"/api/v1/orders\", h.CreateOrder)\n",
            "    return r\n",
            "}\n\n",
            "// CreateOrder validates incoming order requests and calls BillingService.\n",
            "func (h *OrderHandler) CreateOrder(w http.ResponseWriter, r *http.Request) {\n",
            "    _ = \"SECRET_POLYGLOT_BODY_GO_9922\"\n",
            "    _ = h.grpcConn.Invoke(context.Background(), \"/billing.v1.BillingService/Charge\", nil, nil)\n",
            "    w.WriteHeader(http.StatusCreated)\n",
            "}\n",
        ),
    );
    repo.write_file(
        "gateway/handler_test.go",
        concat!(
            "package gateway\n\n",
            "import \"testing\"\n\n",
            "func TestCreateOrder(t *testing.T) {\n",
            "    h := &OrderHandler{}\n",
            "    h.CreateOrder(nil, nil)\n",
            "}\n",
        ),
    );

    // 4. Protobuf schema
    repo.write_file(
        "proto/billing.proto",
        concat!(
            "syntax = \"proto3\";\n",
            "package billing.v1;\n\n",
            "message ChargeRequest {\n",
            "  string order_id = 1;\n",
            "}\n\n",
            "message ChargeReply {\n",
            "  bool ok = 1;\n",
            "}\n\n",
            "service BillingService {\n",
            "  rpc Charge (ChargeRequest) returns (ChargeReply);\n",
            "}\n",
        ),
    );

    // 5. Java service (`implements`, gRPC provider, calls repository -> `writesTo` SQL)
    repo.write_file(
        "billing-service/pom.xml",
        concat!(
            "<project>\n",
            "  <modelVersion>4.0.0</modelVersion>\n",
            "  <groupId>com.acme</groupId>\n",
            "  <artifactId>billing-service</artifactId>\n",
            "  <version>1.0.0</version>\n",
            "  <dependencies>\n",
            "    <dependency><groupId>org.springframework.boot</groupId><artifactId>spring-boot-starter-web</artifactId></dependency>\n",
            "  </dependencies>\n",
            "</project>\n",
        ),
    );
    repo.write_file(
        "billing-service/src/main/java/com/acme/billing/PaymentProcessor.java",
        "package com.acme.billing;\n\npublic interface PaymentProcessor {\n    boolean process(String orderId);\n}\n",
    );
    repo.write_file(
        "billing-service/src/main/java/com/acme/billing/StripePaymentProcessor.java",
        "package com.acme.billing;\n\npublic class StripePaymentProcessor implements PaymentProcessor {\n    public boolean process(String orderId) {\n        return !orderId.isEmpty();\n    }\n}\n",
    );
    repo.write_file(
        "billing-service/src/main/java/com/acme/billing/OrderRepository.java",
        concat!(
            "package com.acme.billing;\n\n",
            "public class OrderRepository {\n",
            "    public void recordCharge(String orderId) {\n",
            "        String sql = \"INSERT INTO orders (id) VALUES (?)\";\n",
            "        String _body = \"SECRET_POLYGLOT_BODY_JAVA_9933\";\n",
            "    }\n",
            "}\n",
        ),
    );
    repo.write_file(
        "billing-service/src/main/java/com/acme/billing/BillingServiceImpl.java",
        concat!(
            "package com.acme.billing;\n\n",
            "import io.grpc.stub.StreamObserver;\n\n",
            "public class BillingServiceImpl extends BillingServiceGrpc.BillingServiceImplBase {\n",
            "    private final OrderRepository repo = new OrderRepository();\n",
            "    @Override\n",
            "    public void charge(ChargeRequest request, StreamObserver<ChargeReply> responseObserver) {\n",
            "        repo.recordCharge(request.getOrderId());\n",
            "        responseObserver.onCompleted();\n",
            "    }\n",
            "}\n",
        ),
    );

    // 6. Kotlin service (`extends`, `readsFrom`)
    repo.write_file(
        "ledger-svc/build.gradle.kts",
        "plugins { kotlin(\"jvm\") }\ndependencies { implementation(\"io.ktor:ktor-server-core:2.3.0\") }\n",
    );
    repo.write_file(
        "ledger-svc/src/main/kotlin/com/acme/ledger/LedgerWriter.kt",
        concat!(
            "package com.acme.ledger\n\n",
            "open class BaseLedger\n",
            "class AuditLedger : BaseLedger() {\n",
            "    fun readOrders(): String {\n",
            "        return \"SELECT id FROM orders\"\n",
            "    }\n",
            "}\n",
        ),
    );

    // 7. Rust worker + Rust test (`writesTo`, `gr:verifies`)
    repo.write_file(
        "rust-worker/Cargo.toml",
        "[package]\nname = \"rust-worker\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nserde = \"1.0\"\n",
    );
    repo.write_file("rust-worker/src/lib.rs", "pub mod worker;\n");
    repo.write_file(
        "rust-worker/src/worker.rs",
        concat!(
            "/// Settles an order in the SQL orders table.\n",
            "pub fn settle_order(order_id: &str) -> bool {\n",
            "    let _sql = \"UPDATE orders SET status = 'settled' WHERE id = $1\";\n",
            "    let _secret = \"SECRET_POLYGLOT_BODY_RUST_9944\";\n",
            "    !order_id.is_empty()\n",
            "}\n",
        ),
    );
    repo.write_file(
        "rust-worker/tests/worker_test.rs",
        concat!(
            "use rust_worker::worker::settle_order;\n\n",
            "#[test]\n",
            "fn verifies_settle_order() {\n",
            "    assert!(settle_order(\"ord-1\"));\n",
            "}\n",
        ),
    );

    // 8. Python analytics (`readsFrom`)
    repo.write_file(
        "analytics/pyproject.toml",
        "[project]\nname = \"analytics\"\nversion = \"0.1.0\"\ndependencies = [\"fastapi>=0.115\"]\n",
    );
    repo.write_file(
        "analytics/etl.py",
        concat!(
            "def summarize_orders():\n",
            "    query = \"SELECT id FROM orders\"\n",
            "    return query\n",
        ),
    );

    // 9. C# service (`implements`)
    repo.write_file(
        "dotnet/Notifier.csproj",
        "<Project Sdk=\"Microsoft.NET.Sdk\"><ItemGroup><PackageReference Include=\"MassTransit\" Version=\"8.2.0\" /></ItemGroup></Project>\n",
    );
    repo.write_file(
        "dotnet/Notifier.cs",
        concat!(
            "namespace Acme.Notify;\n\n",
            "public interface INotifier {\n    void Send(string id);\n}\n\n",
            "public class EmailNotifier : INotifier {\n",
            "    public void Send(string id) {}\n",
            "}\n",
        ),
    );

    // 10. PHP webhook controller (`extends`)
    repo.write_file(
        "php-webhook/composer.json",
        r#"{"name":"acme/webhook","require":{"laravel/framework":"^11.0"}}"#,
    );
    repo.write_file(
        "php-webhook/WebhookController.php",
        concat!(
            "<?php\nnamespace App\\Http;\n\n",
            "class BaseController {}\n",
            "class WebhookController extends BaseController {\n",
            "    public function handle(): void {}\n",
            "}\n",
        ),
    );

    // 11. Ruby background job (`extends`)
    repo.write_file(
        "ruby-jobs/Gemfile",
        "source 'https://rubygems.org'\ngem 'sidekiq'\n",
    );
    repo.write_file(
        "ruby-jobs/settlement_job.rb",
        concat!(
            "class ApplicationJob\nend\n\n",
            "class SettlementJob < ApplicationJob\n",
            "  def perform(order_id)\n",
            "    order_id\n",
            "  end\n",
            "end\n",
        ),
    );

    // 12. C++ crypto module (`implements` + header/source pairing)
    repo.write_file(
        "native-crypto/CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.20)\nproject(native_crypto)\n",
    );
    repo.write_file(
        "native-crypto/include/hmac.hpp",
        concat!(
            "#pragma once\n",
            "namespace crypto {\n",
            "class Signer {\npublic:\n    virtual ~Signer() = default;\n    virtual bool sign() = 0;\n};\n",
            "class HmacSigner : public Signer {\npublic:\n    bool sign() override;\n};\n",
            "}\n",
        ),
    );
    repo.write_file(
        "native-crypto/src/hmac.cpp",
        concat!(
            "#include \"../include/hmac.hpp\"\n",
            "namespace crypto {\n",
            "bool HmacSigner::sign() { return true; }\n",
            "}\n",
        ),
    );

    // 13. SQL schema (`DataStore`)
    repo.write_file(
        "migrations/001_orders.sql",
        "CREATE TABLE orders (\n    id TEXT PRIMARY KEY,\n    status TEXT NOT NULL\n);\n",
    );

    repo.git_commit_all("chore: seed 13-language enterprise polyglot repo");

    // Initialize and run cold `grafr index`.
    let init_json = repo
        .run_grafr(&["init", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        init_json["index"]["parse_error_modules"].as_u64(),
        Some(0),
        "polyglot enterprise repo must parse with 0 errors: {init_json}"
    );
    repo.run_grafr(&["shapes", "add-template", "no-circular-modules"])
        .assert_success();

    // Curate domain concepts & bindings so Overview + Portal export show rich capability breakdown.
    repo.write_file(
        ".grafr/vocabulary.ttl",
        concat!(
            "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
            "@prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n\n",
            "<urn:grafr:concept:commerce> a skos:Concept ;\n",
            "    gr:curationState \"curated\" ;\n",
            "    skos:definition \"Enterprise commerce and billing platform.\" ;\n",
            "    skos:prefLabel \"Enterprise Commerce\" .\n\n",
            "<urn:grafr:concept:order-intake> a skos:Concept ;\n",
            "    gr:curationState \"curated\" ;\n",
            "    skos:broader <urn:grafr:concept:commerce> ;\n",
            "    skos:definition \"Customer order submission and API gateway.\" ;\n",
            "    skos:prefLabel \"Order Intake\" .\n\n",
            "<urn:grafr:concept:billing-settlement> a skos:Concept ;\n",
            "    gr:curationState \"curated\" ;\n",
            "    skos:broader <urn:grafr:concept:commerce> ;\n",
            "    skos:definition \"Payment charging, ledger, and order settlement.\" ;\n",
            "    skos:prefLabel \"Billing & Settlement\" .\n",
        ),
    );
    repo.write_file(
        ".grafr/semantic/commerce.trig",
        concat!(
            "@prefix gr: <https://grafr.dev/ontology/core#> .\n\n",
            "<urn:grafr:graph:semantic> {\n",
            "    <urn:grafr:binding:b01> a gr:SemanticBinding ;\n",
            "        gr:boundConcept <urn:grafr:concept:order-intake> ;\n",
            "        gr:curationState \"curated\" ;\n",
            "        gr:driftState \"verified\" ;\n",
            "        gr:subjectEntity <urn:grafr:entity:frontend/src/ordersClient.ts> .\n\n",
            "    <urn:grafr:binding:b02> a gr:SemanticBinding ;\n",
            "        gr:boundConcept <urn:grafr:concept:order-intake> ;\n",
            "        gr:curationState \"curated\" ;\n",
            "        gr:driftState \"verified\" ;\n",
            "        gr:subjectEntity <urn:grafr:entity:gateway/handler.go> .\n\n",
            "    <urn:grafr:binding:b03> a gr:SemanticBinding ;\n",
            "        gr:boundConcept <urn:grafr:concept:billing-settlement> ;\n",
            "        gr:curationState \"curated\" ;\n",
            "        gr:driftState \"verified\" ;\n",
            "        gr:subjectEntity <urn:grafr:entity:billing-service/src/main/java/com/acme/billing/BillingServiceImpl.java> .\n\n",
            "    <urn:grafr:binding:b04> a gr:SemanticBinding ;\n",
            "        gr:boundConcept <urn:grafr:concept:billing-settlement> ;\n",
            "        gr:curationState \"curated\" ;\n",
            "        gr:driftState \"verified\" ;\n",
            "        gr:subjectEntity <urn:grafr:entity:rust-worker/src/worker.rs> .\n",
            "}\n",
        ),
    );

    // Cold re-index via `grafr index --json`.
    let cold_index = repo
        .run_grafr(&["index", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(cold_index["parse_error_modules"].as_u64(), Some(0));

    // Verify all 13 languages/schemas are materialized in `graph:actual`.
    let lang_rows = sparql_rows(
        repo,
        "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT DISTINCT ?lang WHERE { GRAPH <urn:grafr:graph:actual> { ?m a gr:Module ; gr:language ?lang . } }",
    );
    let langs: BTreeSet<&str> = lang_rows
        .iter()
        .filter_map(|r| r.get("lang").map(String::as_str))
        .collect();
    for expected_lang in [
        "typescript",
        "openapi",
        "go",
        "protobuf",
        "java",
        "kotlin",
        "rust",
        "python",
        "csharp",
        "php",
        "ruby",
        "cpp",
        "sql",
    ] {
        assert!(
            langs.contains(expected_lang),
            "expected language '{expected_lang}' in graph:actual; got={langs:?}"
        );
    }

    // Verify cross-language ContractLink stitching + directional predicates.
    let ts_submit = code_entity_iri("frontend/src/ordersClient.ts", "submitOrder")
        .as_str()
        .to_string();
    let openapi_create = code_entity_iri("specs/orders.openapi.yaml", "createOrder")
        .as_str()
        .to_string();
    let go_create = code_entity_iri("gateway/handler.go", "OrderHandler::CreateOrder")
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
    let rust_settle = code_entity_iri("rust-worker/src/worker.rs", "settle_order")
        .as_str()
        .to_string();
    let python_etl = code_entity_iri("analytics/etl.py", "summarize_orders")
        .as_str()
        .to_string();
    let kotlin_read = code_entity_iri(
        "ledger-svc/src/main/kotlin/com/acme/ledger/LedgerWriter.kt",
        "AuditLedger::readOrders",
    )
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
        (&rust_settle, "writesTo", &sql_orders),
        (&python_etl, "readsFrom", &sql_orders),
        (&kotlin_read, "readsFrom", &sql_orders),
    ] {
        assert!(
            ask_actual(repo, &format!("<{src}> gr:{pred} <{dst}> .")),
            "expected ({src} gr:{pred} {dst})"
        );
    }

    // Verify `gr:implements` and `gr:extends` across Java, Kotlin, C#, PHP, Ruby, C++.
    assert_resolved_relation(
        repo,
        code_entity_iri(
            "billing-service/src/main/java/com/acme/billing/StripePaymentProcessor.java",
            "StripePaymentProcessor",
        )
        .as_str(),
        "implements",
        code_entity_iri(
            "billing-service/src/main/java/com/acme/billing/PaymentProcessor.java",
            "PaymentProcessor",
        )
        .as_str(),
    );
    assert_resolved_relation(
        repo,
        code_entity_iri("dotnet/Notifier.cs", "Acme.Notify.EmailNotifier").as_str(),
        "implements",
        code_entity_iri("dotnet/Notifier.cs", "Acme.Notify.INotifier").as_str(),
    );
    assert_resolved_relation(
        repo,
        code_entity_iri("native-crypto/include/hmac.hpp", "crypto::HmacSigner").as_str(),
        "implements",
        code_entity_iri("native-crypto/include/hmac.hpp", "crypto::Signer").as_str(),
    );
    assert_resolved_relation(
        repo,
        code_entity_iri(
            "ledger-svc/src/main/kotlin/com/acme/ledger/LedgerWriter.kt",
            "AuditLedger",
        )
        .as_str(),
        "extends",
        code_entity_iri(
            "ledger-svc/src/main/kotlin/com/acme/ledger/LedgerWriter.kt",
            "BaseLedger",
        )
        .as_str(),
    );
    assert_resolved_relation(
        repo,
        code_entity_iri(
            "php-webhook/WebhookController.php",
            r"App\Http\WebhookController",
        )
        .as_str(),
        "extends",
        code_entity_iri(
            "php-webhook/WebhookController.php",
            r"App\Http\BaseController",
        )
        .as_str(),
    );
    assert_resolved_relation(
        repo,
        code_entity_iri("ruby-jobs/settlement_job.rb", "SettlementJob").as_str(),
        "extends",
        code_entity_iri("ruby-jobs/settlement_job.rb", "ApplicationJob").as_str(),
    );

    // Verify `gr:verifies` test traceability in Go and Rust.
    let go_test = code_entity_iri("gateway/handler_test.go", "TestCreateOrder")
        .as_str()
        .to_string();
    let rust_test = code_entity_iri("rust-worker/tests/worker_test.rs", "verifies_settle_order")
        .as_str()
        .to_string();
    assert!(ask_actual(
        repo,
        &format!("<{go_test}> gr:isTestEntity true ; gr:verifies <{go_create}> ."),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{rust_test}> gr:isTestEntity true ; gr:verifies <{rust_settle}> ."),
    ));

    // Verify ExternalSymbol extraction across ecosystems.
    for (eco, pkg) in [
        ("npm", "axios"),
        ("go", "github.com/go-chi/chi/v5"),
        ("pypi", "fastapi"),
        ("nuget", "MassTransit"),
        ("composer", "laravel/framework"),
        ("rubygems", "sidekiq"),
        ("cargo", "serde"),
    ] {
        let ext_iri = external_symbol_iri(eco, pkg, None).as_str().to_string();
        assert!(
            ask_actual(repo, &format!("<{ext_iri}> a gr:ExternalSymbol .")),
            "expected ExternalSymbol {ext_iri}"
        );
    }

    // Launch Studio/API daemon and query REST endpoints.
    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("serve port") as u16;
    let daemon_meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = daemon_meta["token"].as_str().expect("daemon token");
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();

    // Verify `linked_test_count` via `/api/v1/graph/neighborhood` and `/api/v1/graph/hierarchy`.
    let rust_settle_q = rust_settle.replace('#', "%23");
    let nb: serde_json::Value = http
        .get(format!(
            "{base}/api/v1/graph/neighborhood?iri={rust_settle_q}&hops=1"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET neighborhood")
        .error_for_status()
        .expect("200 OK on neighborhood")
        .json()
        .await
        .expect("parse neighborhood JSON");
    assert!(
        nb["linked_test_count"].as_u64().unwrap_or(0) >= 1,
        "expected linked_test_count >= 1 on tested rust_settle: {nb}"
    );

    let worker_mod = module_iri("rust-worker/src/worker.rs").as_str().to_string();
    let l3: serde_json::Value = http
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=3&parent={worker_mod}"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET hierarchy level 3")
        .error_for_status()
        .expect("200 OK on hierarchy")
        .json()
        .await
        .expect("parse hierarchy JSON");
    let settle_node = l3["nodes"]
        .as_array()
        .expect("l3 nodes")
        .iter()
        .find(|n| n["id"] == rust_settle)
        .expect("settle_order node in L3 hierarchy");
    assert!(
        settle_node["linked_test_count"].as_u64().unwrap_or(0) >= 1,
        "expected linked_test_count >= 1 on L3 hierarchy node: {settle_node}"
    );

    // Verify Path Finder across 4+ language hops (`/api/v1/graph/paths`).
    let ts_q = ts_submit.replace('#', "%23");
    let sql_q = sql_orders.replace('#', "%23");
    let paths: serde_json::Value = http
        .get(format!(
            "{base}/api/v1/graph/paths?from={ts_q}&to={sql_q}&max_depth=8"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET /api/v1/graph/paths")
        .error_for_status()
        .expect("200 OK on /api/v1/graph/paths")
        .json()
        .await
        .expect("parse paths JSON");
    assert_eq!(paths["found"], true, "expected polyglot path: {paths}");
    let first_steps = paths["paths"][0]["steps"]
        .as_array()
        .expect("path steps array");
    assert!(
        first_steps.len() >= 4,
        "expected 4+ language hops from TS to SQL, got {}: {paths}",
        first_steps.len()
    );

    // Verify Executive Overview (`/api/v1/graph/overview`).
    let overview: serde_json::Value = http
        .get(format!("{base}/api/v1/graph/overview"))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET /api/v1/graph/overview")
        .error_for_status()
        .expect("200 OK on /api/v1/graph/overview")
        .json()
        .await
        .expect("parse overview JSON");
    assert!(
        overview["executive_summary"]["total_capabilities"]
            .as_u64()
            .unwrap_or(0)
            >= 3
    );
    assert!(
        overview["executive_summary"]["total_datastores"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );
    assert!(
        !overview["data_access_matrix"]
            .as_array()
            .expect("data_access_matrix")
            .is_empty()
    );
    assert!(
        !overview["vendor_footprint"]
            .as_array()
            .expect("vendor_footprint")
            .is_empty()
    );
    assert!(
        !overview["guardrails"]
            .as_array()
            .expect("guardrails")
            .is_empty()
    );

    // Verify `grafr export html --single-file --redact-source` emits zero leaked source strings or host paths.
    let single_portal = repo.path().join("enterprise-portal.html");
    repo.run_grafr(&[
        "export",
        "html",
        "--out",
        single_portal.to_str().unwrap(),
        "--single-file",
        "--redact-source",
    ])
    .assert_success();

    let html = fs::read_to_string(&single_portal).expect("read exported portal HTML");
    assert!(
        !html.contains(&host_root) && !html.contains(&canonical_root),
        "redacted HTML portal must never leak host workspace path"
    );
    assert!(
        !html.contains(token),
        "redacted HTML portal must never leak daemon bearer token"
    );
    for (idx, body_marker) in [
        "SECRET_POLYGLOT_BODY_TS_9911",
        "SECRET_POLYGLOT_BODY_GO_9922",
        "SECRET_POLYGLOT_BODY_JAVA_9933",
        "SECRET_POLYGLOT_BODY_RUST_9944",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            !html.contains(body_marker),
            "redacted HTML portal must never leak raw function body marker #{idx}"
        );
    }
    let snap = extract_inline_snapshot_json(&html);
    assert_eq!(snap["redacted"], true);
    assert!(
        snap["source_snippets"]
            .as_object()
            .expect("source_snippets")
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v03_closed_loop_mcp_drafting_approval_reconciliation_and_receipts_end_to_end() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let trust_ledger = ws.non_git_dir().join("v03-e2e-trust.json");
    let trust_str = trust_ledger.to_str().expect("utf8 trust path");
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_TRUST_STORE_PATH", trust_str);

    // Seed baseline Rust project.
    repo.write_file(".gitignore", "/target/\nCargo.lock\n/target-artifacts/\n");
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"v03-closed-loop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod infra;\npub mod legacy;\n",
    );
    repo.write_file(
        "src/api.rs",
        "pub fn checkout(amount: u64) -> bool {\n    let _route = \"/api/v1/checkout\";\n    amount > 0\n}\n",
    );
    repo.write_file(
        "src/infra.rs",
        "pub fn db_write(amount: u64) -> bool {\n    amount > 0\n}\n",
    );
    repo.write_file(
        "src/legacy.rs",
        "pub fn legacy_charge(amount: u64) -> bool {\n    amount > 0\n}\n",
    );
    repo.write_file(
        "tests/smoke_test.rs",
        "use v03_closed_loop::api::checkout;\n\n#[test]\nfn verifies_checkout() {\n    assert!(checkout(10));\n}\n",
    );

    repo.run_grafr(&["init"]).assert_success();

    // Configure deterministic trusted Behavioral Gate commands (`full` and `scoped` for `affected` mode).
    let cfg = repo.read_file(".grafr/config.toml");
    let updated_cfg = cfg.replace(
        "[verification]\ntypecheck = []\nlint = []\ntest = []",
        "[verification]\ntypecheck = [\"cargo check --quiet\"]\nlint = []\ntest = [\"cargo test --quiet\"]\n\n[verification.scoped]\n\"src/billing_v2.rs\" = [\"cargo test --quiet\"]",
    );
    repo.write_file(".grafr/config.toml", updated_cfg);
    repo.run_grafr(&["trust", "--yes"]).assert_success();

    // Standing SHACL Architectural Invariant: `src/api.rs` must never call or depend on `src/infra.rs`.
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "forbid-dependency",
        "--from",
        "src/api.rs",
        "--to",
        "src/infra.rs",
    ])
    .assert_success();

    // Curate domain vocabulary + baseline binding so `search_architecture` & `analyze_impact` have rich semantics.
    repo.write_file(
        ".grafr/vocabulary.ttl",
        concat!(
            "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
            "@prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n\n",
            "<urn:grafr:concept:billing> a skos:Concept ;\n",
            "    gr:curationState \"curated\" ;\n",
            "    skos:definition \"Payment checkout and billing execution.\" ;\n",
            "    skos:prefLabel \"Billing\" .\n",
        ),
    );
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:checkout_base> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/api.rs#checkout> ;
                    gr:boundConcept <urn:grafr:concept:billing> ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" ;
                    rdfs:comment "Primary checkout handler." .
            }
        }
        "#,
    ])
    .assert_success();

    repo.git_commit_all("chore: baseline v0.3.0 closed-loop repo");
    let initial_desired = repo.read_file(".grafr/desired.trig");

    // External coding agent connects over `stdio` MCP (`grafr mcp`).
    let mut stdio_cmd = tokio::process::Command::new(ws.grafr_bin());
    stdio_cmd.current_dir(repo.path()).arg("mcp");
    let mcp =
        ().serve(TokioChildProcess::new(stdio_cmd).expect("spawn grafr mcp"))
            .await
            .expect("connect stdio MCP");

    // 1. `search_architecture` -> `analyze_impact`
    let search = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("search_architecture")
                .with_arguments(json_args(serde_json::json!({ "query": "checkout" }))),
        )
        .await
        .expect("search_architecture"),
    );
    assert!(
        search["total_matches"].as_u64().unwrap_or(0) >= 1,
        "expected checkout match in search_architecture: {search}"
    );

    let impact = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("analyze_impact").with_arguments(json_args(
                serde_json::json!({ "target": "urn:grafr:entity:src/api.rs#checkout" }),
            )),
        )
        .await
        .expect("analyze_impact"),
    );
    assert!(
        impact["affected_capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["pref_label"] == "Billing"),
        "expected Billing in affected_capabilities: {impact}"
    );

    // 2. Agent calls `propose_change_plan` with ScopeFence, RequireEntity, RequireContract,
    //    FreezeInterface, RequireTest, and an intentional SHACL-violating RequireRelation (`src/api.rs` -> `src/infra.rs`).
    let bad_draft = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("propose_change_plan").with_arguments(json_args(
                serde_json::json!({
                    "summary": "Initial draft with forbidden direct infra call",
                    "agent_id": "v03-mcp-agent",
                    "scope_fence": {
                        "allowed_prefixes": ["src/billing_v2.rs", "src/api.rs", "src/lib.rs", "tests/billing_test.rs", "migrations/001_billing.sql"],
                        "frozen_prefixes": ["src/legacy.rs"],
                        "intent_prompt": "Only modify billing_v2, api, lib, billing_test, and 001_billing.sql; keep legacy.rs frozen"
                    },
                    "require_entities": [
                        {
                            "entity_kind": "Callable",
                            "repo_path": "src/billing_v2.rs",
                            "qualified_name": "charge_v2",
                            "bound_concept": "billing",
                            "intent_prompt": "Implement v2 charge callable"
                        }
                    ],
                    "require_relations": [
                        {
                            "source": "urn:grafr:entity:src/api.rs#checkout",
                            "target": "urn:grafr:entity:src/infra.rs#db_write",
                            "relation_kind": "calls"
                        }
                    ],
                    "require_contracts": [
                        {
                            "contract_key": "sql:billing_charges",
                            "polarity": "provider",
                            "intent_prompt": "Expose billing_charges table contract"
                        }
                    ],
                    "freeze_interfaces": [
                        {
                            "target_entity": "urn:grafr:entity:src/legacy.rs#legacy_charge",
                            "intent_prompt": "Do not break legacy_charge signature"
                        }
                    ],
                    "require_tests": [
                        {
                            "target": "urn:grafr:entity:src/billing_v2.rs#charge_v2",
                            "intent_prompt": "Add unit test verifying charge_v2"
                        }
                    ]
                }),
            )),
        )
        .await
        .expect("propose_change_plan (violating)"),
    );
    assert_eq!(bad_draft["approval_required"], true);
    assert_eq!(bad_draft["simulation"]["predicted_passed"], false);

    // 3. `simulate_change_plan` on `"draft"` confirms the predicted SHACL violation; `.grafr/desired.trig` is untouched!
    let sim_bad = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("simulate_change_plan")
                .with_arguments(json_args(serde_json::json!({ "source": "draft" }))),
        )
        .await
        .expect("simulate_change_plan bad draft"),
    );
    assert_eq!(sim_bad["predicted_passed"], false);
    assert!(
        !sim_bad["new_violations"].as_array().unwrap().is_empty(),
        "expected predicted SHACL violation on forbidden src/api.rs -> src/infra.rs edge: {sim_bad}"
    );
    assert_eq!(repo.read_file(".grafr/desired.trig"), initial_desired);

    // 4. Agent revises draft via `propose_change_plan` until `simulate_change_plan` predicts pass!
    let clean_draft = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("propose_change_plan").with_arguments(json_args(
                serde_json::json!({
                    "summary": "Clean v2 billing plan routing checkout through billing_v2",
                    "agent_id": "v03-mcp-agent",
                    "scope_fence": {
                        "allowed_prefixes": ["src/billing_v2.rs", "src/api.rs", "src/lib.rs", "tests/billing_test.rs", "migrations/001_billing.sql"],
                        "frozen_prefixes": ["src/legacy.rs"],
                        "intent_prompt": "Only modify billing_v2, api, lib, billing_test, and 001_billing.sql; keep legacy.rs frozen"
                    },
                    "require_entities": [
                        {
                            "entity_kind": "Callable",
                            "repo_path": "src/billing_v2.rs",
                            "qualified_name": "charge_v2",
                            "bound_concept": "billing",
                            "intent_prompt": "Implement v2 charge callable"
                        }
                    ],
                    "require_relations": [
                        {
                            "source": "urn:grafr:entity:src/api.rs#checkout",
                            "target": "urn:grafr:entity:src/billing_v2.rs#charge_v2",
                            "relation_kind": "calls"
                        }
                    ],
                    "require_contracts": [
                        {
                            "contract_key": "sql:billing_charges",
                            "polarity": "provider",
                            "intent_prompt": "Expose billing_charges table contract"
                        }
                    ],
                    "freeze_interfaces": [
                        {
                            "target_entity": "urn:grafr:entity:src/legacy.rs#legacy_charge",
                            "intent_prompt": "Do not break legacy_charge signature"
                        }
                    ],
                    "require_tests": [
                        {
                            "target": "urn:grafr:entity:src/billing_v2.rs#charge_v2",
                            "intent_prompt": "Add unit test verifying charge_v2"
                        }
                    ]
                }),
            )),
        )
        .await
        .expect("propose_change_plan (clean)"),
    );
    assert_eq!(clean_draft["simulation"]["predicted_passed"], true);
    let sim_clean = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("simulate_change_plan")
                .with_arguments(json_args(serde_json::json!({ "source": "draft" }))),
        )
        .await
        .expect("simulate_change_plan clean draft"),
    );
    assert_eq!(sim_clean["predicted_passed"], true);
    assert!(sim_clean["new_violations"].as_array().unwrap().is_empty());

    // `.grafr/desired.trig` is still untouched, and direct SPARQL tamper is rejected.
    assert_eq!(repo.read_file(".grafr/desired.trig"), initial_desired);
    assert_zero_blank_nodes_in_trig("plan-draft.trig", &repo.read_file(".grafr/plan-draft.trig"));
    let tamper_attempt = mcp
        .call_tool(
            CallToolRequestParams::new("query_sparql").with_arguments(json_args(
                serde_json::json!({
                    "query": "INSERT DATA { GRAPH <urn:grafr:graph:desired> { <urn:grafr:plan:illegal> a <https://grafr.dev/ontology/core#RequireEntity> . } }"
                }),
            )),
        )
        .await
        .expect("query_sparql tamper");
    assert_eq!(tamper_attempt.is_error, Some(true));

    // Find the RequireEntity operation IRI from `clean_draft["operation_iris"]`.
    let require_entity_op = clean_draft["operation_iris"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .find(|iri| iri.contains("require-entity"))
        .expect("require-entity IRI in clean_draft")
        .to_string();

    // 5. Human runs `grafr plan approve` and commits the approved Governance Artifact.
    let approved = repo
        .run_grafr(&["plan", "approve", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(approved["active"], true);
    assert_eq!(approved["total_operations"], 6);
    assert!(!repo.path().join(".grafr/plan-draft.trig").exists());
    repo.git_commit_all("chore: human approved v0.3.0 Change Plan");

    // 6. Agent attempts an out-of-scope edit (`src/infra.rs`) -> caught fail-closed by Stage 1 ScopeFence!
    let original_infra = repo.read_file("src/infra.rs");
    repo.write_file(
        "src/infra.rs",
        "pub fn db_write(amount: u64) -> bool {\n    amount > 1\n}\n",
    );
    let out_of_scope_verify = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("verify_changes")
                .with_arguments(json_args(serde_json::json!({ "mode": "fast" }))),
        )
        .await
        .expect("verify_changes out-of-scope"),
    );
    assert_eq!(out_of_scope_verify["passed"], false);
    assert_eq!(out_of_scope_verify["scope_fence_passed"], false);
    assert_eq!(out_of_scope_verify["governance"]["passed"], false);
    assert!(
        out_of_scope_verify["governance"]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["kind"] == "out_of_scope_edit" && v["path"] == "src/infra.rs"),
        "expected OutOfScopeEdit for src/infra.rs: {out_of_scope_verify}"
    );

    // 7. Revert out-of-scope edit and implement in-scope production code + test (`gr:verifies`) + semantic binding.
    repo.write_file("src/infra.rs", original_infra);
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod billing_v2;\npub mod infra;\npub mod legacy;\n",
    );
    repo.write_file(
        "migrations/001_billing.sql",
        "CREATE TABLE billing_charges (\n    id TEXT PRIMARY KEY,\n    amount_cents INTEGER NOT NULL\n);\n",
    );
    repo.write_file(
        "src/billing_v2.rs",
        concat!(
            "/// Executes v2 billing charges for the Billing capability.\n",
            "pub fn charge_v2(amount: u64) -> bool {\n",
            "    let _sql = \"INSERT INTO billing_charges (id, amount_cents) VALUES ($1, $2)\";\n",
            "    amount > 0\n",
            "}\n",
        ),
    );
    repo.write_file(
        "src/api.rs",
        concat!(
            "use crate::billing_v2::charge_v2;\n\n",
            "pub fn checkout(amount: u64) -> bool {\n",
            "    let _route = \"/api/v1/checkout\";\n",
            "    charge_v2(amount)\n",
            "}\n",
        ),
    );
    repo.write_file(
        "tests/billing_test.rs",
        concat!(
            "use v03_closed_loop::billing_v2::charge_v2;\n\n",
            "#[test]\n",
            "fn verifies_charge_v2() {\n",
            "    assert!(charge_v2(42));\n",
            "}\n",
        ),
    );

    // Propose semantic binding for `charge_v2` (satisfying `require_semantic_binding: true`) & bind `RequireEntity`.
    let propose_sem = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("propose_semantic_annotations").with_arguments(json_args(
                serde_json::json!({
                    "agent_id": "v03-mcp-agent",
                    "bindings": [
                        {
                            "subject_entity_iri": "urn:grafr:entity:src/billing_v2.rs#charge_v2",
                            "concept_slug": "billing",
                            "rationale": "Processes v2 billing charges for checkout."
                        }
                    ]
                }),
            )),
        )
        .await
        .expect("propose_semantic_annotations"),
    );
    assert_eq!(propose_sem["bindings_written"], 1);

    let bind_res = extract_tool_json(
        &mcp.call_tool(
            CallToolRequestParams::new("bind_change_operation").with_arguments(json_args(
                serde_json::json!({
                    "operation_iri": require_entity_op,
                    "realized_entity_iri": "urn:grafr:entity:src/billing_v2.rs#charge_v2"
                }),
            )),
        )
        .await
        .expect("bind_change_operation"),
    );
    assert_eq!(bind_res["satisfied"], true, "bind_res={bind_res}");
    assert_eq!(
        bind_res["entity_exists_in_actual"], true,
        "bind_res={bind_res}"
    );
    assert_eq!(
        bind_res["realized_entity_iri"],
        "urn:grafr:entity:src/billing_v2.rs#charge_v2"
    );

    // 8. `verify_changes` passes `"fast"`, `"affected"`, and `"full"`!
    for mode in ["fast", "affected", "full"] {
        let verify = extract_tool_json(
            &mcp.call_tool(
                CallToolRequestParams::new("verify_changes")
                    .with_arguments(json_args(serde_json::json!({ "mode": mode }))),
            )
            .await
            .unwrap_or_else(|e| panic!("verify_changes mode={mode} failed: {e}")),
        );
        assert_eq!(
            verify["passed"], true,
            "expected verify_changes(mode={mode}) to pass: {verify}"
        );
        assert_eq!(verify["mode"], mode);
        assert_eq!(verify["scope_fence_passed"], true);
        assert!(
            verify["test_evidence_summary"]["require_test_satisfied"]
                .as_u64()
                .unwrap_or(0)
                >= 1,
            "expected require_test_satisfied >= 1: {verify}"
        );
    }

    let _ = mcp.cancel().await;

    // 9. `grafr verify --pr-report` and `grafr verify --receipt` emit valid Markdown & deterministic JSON receipt.
    let pr_report_path = repo.path().join("target-artifacts/pr-review.md");
    let receipt_path_1 = repo.path().join("target-artifacts/receipt-1.json");
    let receipt_path_2 = repo.path().join("target-artifacts/receipt-2.json");

    repo.run_grafr(&[
        "verify",
        "--mode",
        "full",
        "--require-bindings",
        "--pr-report",
        pr_report_path.to_str().unwrap(),
        "--receipt",
        receipt_path_1.to_str().unwrap(),
    ])
    .assert_success();
    repo.run_grafr(&[
        "verify",
        "--mode",
        "full",
        "--require-bindings",
        "--receipt",
        receipt_path_2.to_str().unwrap(),
    ])
    .assert_success();

    let pr_md = fs::read_to_string(&pr_report_path).expect("read PR report Markdown");
    assert!(
        pr_md.contains("Grafr Architectural Verification Report") && pr_md.contains("Scope Fence"),
        "expected PR report Markdown headings:\n{pr_md}"
    );
    let receipt_1_raw = fs::read_to_string(&receipt_path_1).expect("read receipt 1");
    let receipt_2_raw = fs::read_to_string(&receipt_path_2).expect("read receipt 2");
    let mut receipt_1: serde_json::Value =
        serde_json::from_str(&receipt_1_raw).expect("parse receipt 1 JSON");
    let mut receipt_2: serde_json::Value =
        serde_json::from_str(&receipt_2_raw).expect("parse receipt 2 JSON");
    // Normalize non-deterministic wall-clock command duration_ms before structural equality check.
    for r in [&mut receipt_1, &mut receipt_2] {
        if let Some(arr) = r["behavioral_results"].as_array_mut() {
            for item in arr {
                item["duration_ms"] = serde_json::json!(0);
            }
        }
    }
    assert_eq!(
        receipt_1, receipt_2,
        "VerificationReceipt JSON output must be deterministic across identical runs"
    );
    assert_eq!(receipt_1["schema_version"], "1");
    assert_eq!(receipt_1["overall_passed"], true);
    assert_eq!(receipt_1["scope_fence_summary"]["passed"], true);
    assert_eq!(receipt_1["plan_convergence"]["unsatisfied_count"], 0);
    assert!(
        !receipt_1["governance_artifact_hashes"]
            .as_object()
            .expect("governance_artifact_hashes")
            .is_empty()
    );

    // 10. `grafr plan complete` clears `.grafr/desired.trig` back to empty at rest!
    let completed = repo
        .run_grafr(&["plan", "complete", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(completed["cleared_operations"], 6);

    let status_after = repo
        .run_grafr(&["plan", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(status_after["active"], false);
    assert_eq!(status_after["total_operations"], 0);

    let final_desired = repo.read_file(".grafr/desired.trig");
    assert!(
        !final_desired.contains("RequireEntity") && !final_desired.contains("ScopeFence"),
        "desired.trig must be empty at rest after `grafr plan complete`:\n{final_desired}"
    );
    let _ = Path::new(".").exists();
}
