use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};
use grafr_test_support::{TestWorkspace, WorktreeHandle};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/polyglot_go_jvm")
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

#[test]
fn golden_go_and_mixed_java_kotlin_corpus_resolves_end_to_end() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    copy_dir_recursive(&fixture_dir(), &fixture_dir(), repo);

    let init_json = repo
        .run_grafr(&["init", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        init_json["index"]["parse_error_modules"].as_u64(),
        Some(0),
        "polyglot_go_jvm fixture must have zero parse errors: {init_json}"
    );
    assert!(
        init_json["index"]["files_indexed"].as_u64().unwrap_or(0) >= 21,
        "expected all 21 Go/Java/Kotlin/SQL/manifest files indexed: {init_json}"
    );

    // 1. ExternalSymbol stubs across Go (`go.mod`) and Maven (`pom.xml` / `build.gradle.kts`).
    for (eco, pkg, sym) in [
        ("go", "github.com/go-chi/chi/v5", None),
        ("go", "github.com/jackc/pgx/v5", None),
        ("go", "github.com/segmentio/kafka-go", None),
        ("go", "google.golang.org/grpc", None),
        (
            "maven",
            "org.springframework.boot:spring-boot-starter-web",
            None,
        ),
        (
            "maven",
            "org.springframework.boot:spring-boot-starter-data-jpa",
            None,
        ),
        ("maven", "org.springframework.kafka:spring-kafka", None),
        ("maven", "io.ktor:ktor-server-core", None),
        ("maven", "org.jetbrains.exposed:exposed-core", None),
    ] {
        let ext_iri = external_symbol_iri(eco, pkg, sym).as_str().to_string();
        assert!(
            ask_actual(repo, &format!("<{ext_iri}> a gr:ExternalSymbol .")),
            "expected ExternalSymbol {ext_iri}"
        );
    }

    // 2. Go microservice: struct embedding, structural interface satisfaction, chi route, SQL, `_test.go` verifies.
    let go_base_repo = code_entity_iri("go_service/internal/orders/repository.go", "BaseRepo")
        .as_str()
        .to_string();
    let go_sql_repo = code_entity_iri("go_service/internal/orders/repository.go", "SqlOrderRepo")
        .as_str()
        .to_string();
    let go_order_store = code_entity_iri("go_service/internal/ports/ports.go", "OrderStore")
        .as_str()
        .to_string();
    let go_event_bus = code_entity_iri("go_service/internal/ports/ports.go", "EventBus")
        .as_str()
        .to_string();
    let go_publish_iface = code_entity_iri(
        "go_service/internal/ports/ports.go",
        "EventBus::PublishOrderCreated",
    )
    .as_str()
    .to_string();
    let go_service_create = code_entity_iri(
        "go_service/internal/orders/service.go",
        "OrderService::CreateOrder",
    )
    .as_str()
    .to_string();
    let go_repo_save = code_entity_iri(
        "go_service/internal/orders/repository.go",
        "SqlOrderRepo::SaveOrder",
    )
    .as_str()
    .to_string();
    let go_repo_load = code_entity_iri(
        "go_service/internal/orders/repository.go",
        "SqlOrderRepo::LoadOrder",
    )
    .as_str()
    .to_string();
    let go_handler_create = code_entity_iri(
        "go_service/internal/orders/handler.go",
        "OrderHandler::CreateOrderHandler",
    )
    .as_str()
    .to_string();
    let go_handler_get = code_entity_iri(
        "go_service/internal/orders/handler.go",
        "OrderHandler::GetOrderHandler",
    )
    .as_str()
    .to_string();
    let go_kafka_pub = code_entity_iri(
        "go_service/internal/events/kafka_publisher.go",
        "KafkaPublisher",
    )
    .as_str()
    .to_string();
    let go_kafka_pub_fn = code_entity_iri(
        "go_service/internal/events/kafka_publisher.go",
        "KafkaPublisher::PublishOrderCreated",
    )
    .as_str()
    .to_string();
    let go_test_create = code_entity_iri(
        "go_service/internal/orders/service_test.go",
        "TestCreateOrder",
    )
    .as_str()
    .to_string();
    let sql_orders = code_entity_iri("go_service/migrations/001_orders.sql", "orders")
        .as_str()
        .to_string();

    assert_resolved_relation(repo, &go_sql_repo, "extends", &go_base_repo);
    assert_resolved_relation(repo, &go_sql_repo, "implements", &go_order_store);
    assert_resolved_relation(repo, &go_kafka_pub, "implements", &go_event_bus);
    assert_resolved_relation(repo, &go_handler_create, "calls", &go_service_create);
    assert_resolved_relation(repo, &go_service_create, "calls", &go_repo_save);
    assert_resolved_relation(repo, &go_service_create, "calls", &go_publish_iface);
    assert_resolved_relation(repo, &go_test_create, "verifies", &go_service_create);

    assert!(ask_actual(
        repo,
        &format!(
            "<{go_handler_create}> a gr:Endpoint ; gr:hasRole gr:HttpHandler ; gr:contractKey \"http:POST:/api/v1/orders\" ."
        ),
    ));
    assert!(ask_actual(
        repo,
        &format!(
            "<{go_handler_get}> a gr:Endpoint ; gr:hasRole gr:HttpHandler ; gr:contractKey \"http:GET:/api/v1/orders/{{}}\" ."
        ),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{go_repo_load}> gr:readsFrom <{sql_orders}> ; gr:hasRole gr:Repository ."),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{go_repo_save}> gr:writesTo <{sql_orders}> ; gr:hasRole gr:Repository ."),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{go_test_create}> gr:isTestEntity true ; gr:verifies <{go_service_create}> ."),
    ));

    // 3. Mixed Java + Kotlin multi-module Spring/Gradle repo.
    let java_iface = code_entity_iri(
        "jvm_service/src/main/java/com/acme/billing/LedgerService.java",
        "LedgerService",
    )
    .as_str()
    .to_string();
    let kotlin_impl = code_entity_iri(
        "jvm_service/src/main/kotlin/com/acme/billing/DefaultLedgerService.kt",
        "DefaultLedgerService",
    )
    .as_str()
    .to_string();
    let kotlin_record = code_entity_iri(
        "jvm_service/src/main/kotlin/com/acme/billing/DefaultLedgerService.kt",
        "DefaultLedgerService::recordEntry",
    )
    .as_str()
    .to_string();
    let kotlin_format = code_entity_iri(
        "jvm_service/src/main/kotlin/com/acme/billing/DefaultLedgerService.kt",
        "formatLedgerAmount",
    )
    .as_str()
    .to_string();
    let java_ctrl_post = code_entity_iri(
        "jvm_service/src/main/java/com/acme/billing/OrderController.java",
        "OrderController::recordOrderBilling",
    )
    .as_str()
    .to_string();
    let java_ctrl_get = code_entity_iri(
        "jvm_service/src/main/java/com/acme/billing/OrderController.java",
        "OrderController::getOrder",
    )
    .as_str()
    .to_string();
    let java_repo_find = code_entity_iri(
        "jvm_service/src/main/java/com/acme/billing/OrderRepository.java",
        "OrderRepository::findOrderById",
    )
    .as_str()
    .to_string();
    let java_order_entity = code_entity_iri(
        "jvm_service/src/main/java/com/acme/billing/OrderEntity.java",
        "OrderEntity",
    )
    .as_str()
    .to_string();
    let ktor_routes = code_entity_iri(
        "jvm_service/src/main/kotlin/com/acme/billing/KtorBillingRoutes.kt",
        "configureBillingRoutes",
    )
    .as_str()
    .to_string();
    let ktor_exposed_tbl = code_entity_iri(
        "jvm_service/src/main/kotlin/com/acme/billing/KtorBillingRoutes.kt",
        "LedgerEntriesTable",
    )
    .as_str()
    .to_string();
    let kotlin_kafka_consumer = code_entity_iri(
        "jvm_service/src/main/kotlin/com/acme/billing/BillingKafkaConsumer.kt",
        "BillingKafkaConsumer::onOrderCreated",
    )
    .as_str()
    .to_string();
    let java_test = code_entity_iri(
        "jvm_service/src/test/java/com/acme/billing/OrderControllerTest.java",
        "OrderControllerTest::testRecordOrderBilling",
    )
    .as_str()
    .to_string();
    let kotlin_test = code_entity_iri(
        "jvm_service/src/test/kotlin/com/acme/billing/DefaultLedgerServiceTest.kt",
        "DefaultLedgerServiceTest::recordsEntryAndFormatsAmount",
    )
    .as_str()
    .to_string();

    // Cross-language Kotlin <-> Java inheritance and calls
    assert_resolved_relation(repo, &kotlin_impl, "implements", &java_iface);
    assert_resolved_relation(repo, &java_ctrl_post, "calls", &kotlin_record);
    assert_resolved_relation(repo, &java_ctrl_get, "calls", &java_repo_find);
    assert_resolved_relation(repo, &kotlin_kafka_consumer, "calls", &kotlin_record);

    // `@RequestMapping` prefix composition + Ktor routing + JPA/Exposed DataStores + Kafka bridge
    assert!(ask_actual(
        repo,
        &format!(
            "<{java_ctrl_get}> a gr:Endpoint ; gr:hasRole gr:HttpHandler ; gr:contractKey \"http:GET:/api/v1/billing/orders/{{}}\" ."
        ),
    ));
    assert!(ask_actual(
        repo,
        &format!(
            "<{java_ctrl_post}> a gr:Endpoint ; gr:hasRole gr:HttpHandler ; gr:contractKey \"http:POST:/api/v1/billing/orders\" ."
        ),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{ktor_routes}> gr:contractKey \"http:GET:/api/v1/ktor/ledger/{{}}\" ."),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{ktor_exposed_tbl}> a gr:DataStore ."),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{java_order_entity}> a gr:DataStore ."),
    ));
    assert!(ask_actual(
        repo,
        &format!(
            "<{java_repo_find}> gr:readsFrom <{java_order_entity}> ; gr:hasRole gr:Repository ."
        ),
    ));
    assert!(ask_actual(
        repo,
        &format!(
            "<{go_kafka_pub_fn}> gr:publishesTo <{kotlin_kafka_consumer}> ; gr:hasRole gr:EventPublisher ."
        ),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{kotlin_kafka_consumer}> gr:hasRole gr:EventConsumer ."),
    ));

    // JUnit / Kotest `gr:verifies`
    assert!(ask_actual(
        repo,
        &format!("<{java_test}> gr:isTestEntity true ; gr:verifies <{kotlin_record}> ."),
    ));
    assert!(ask_actual(
        repo,
        &format!(
            "<{kotlin_test}> gr:isTestEntity true ; gr:verifies <{kotlin_record}> ; gr:verifies <{kotlin_format}> ."
        ),
    ));

    // 4. Parse-error recovery across Go, Java, and Kotlin.
    repo.write_file(
        "go_service/internal/orders/wip_broken.go",
        "package orders\n\nfunc Broken(x int {\n    return\n}\n\nfunc HealthyAfterError() int {\n    return 42\n}\n",
    );
    repo.write_file(
        "jvm_service/src/main/java/com/acme/billing/WipBroken.java",
        "package com.acme.billing;\n\npublic class WipBroken {\n    public void broken( {\n}\n\npublic class HealthyAfterJavaError {\n    public int ok() { return 1; }\n}\n",
    );
    repo.write_file(
        "jvm_service/src/main/kotlin/com/acme/billing/WipBroken.kt",
        "package com.acme.billing\n\nfun brokenFn(x: Int {\n    return\n\nfun healthyAfterKotlinError(): Int = 7\n",
    );

    let reindex_json = repo
        .run_grafr(&["index", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        reindex_json["parse_error_modules"].as_u64(),
        Some(3),
        "expected 3 parse-error modules for malformed WIP files: {reindex_json}"
    );

    for (rel, sym) in [
        (
            "go_service/internal/orders/wip_broken.go",
            "HealthyAfterError",
        ),
        (
            "jvm_service/src/main/java/com/acme/billing/WipBroken.java",
            "HealthyAfterJavaError",
        ),
        (
            "jvm_service/src/main/kotlin/com/acme/billing/WipBroken.kt",
            "healthyAfterKotlinError",
        ),
    ] {
        let mod_iri = module_iri(rel).as_str().to_string();
        let sym_iri = code_entity_iri(rel, sym).as_str().to_string();
        let rows = sparql_rows(
            repo,
            &format!(
                "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?err WHERE {{ GRAPH <urn:grafr:graph:actual> {{ <{mod_iri}> gr:hasParseError ?err . <{sym_iri}> gr:qualifiedName ?qn . }} }}"
            ),
        );
        assert_eq!(
            rows.len(),
            1,
            "expected recovered entity {sym_iri} in parse-error module {mod_iri}"
        );
        assert_eq!(rows[0]["err"], "true");
    }
}
