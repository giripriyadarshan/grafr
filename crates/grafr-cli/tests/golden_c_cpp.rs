use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};
use grafr_test_support::{TestWorkspace, WorktreeHandle};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/polyglot_c_cpp")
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

#[test]
fn golden_c_cpp_corpus_resolves_includes_pairing_interfaces_ffi_tests_and_no_stdlib_pollution() {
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
        "polyglot_c_cpp fixture must have zero parse errors: {init_json}"
    );
    assert!(
        init_json["index"]["files_indexed"].as_u64().unwrap_or(0) >= 11,
        "expected all 11 C/C++/manifest files indexed: {init_json}"
    );

    // 1. `#include` resolution (`dependsOn`, `Resolved`)
    assert_resolved_relation(
        repo,
        module_iri("src/ledger.cpp").as_str(),
        "dependsOn",
        module_iri("include/billing/ledger.hpp").as_str(),
    );
    assert_resolved_relation(
        repo,
        module_iri("include/billing/ledger.hpp").as_str(),
        "dependsOn",
        module_iri("include/billing/gateway.hpp").as_str(),
    );
    assert_resolved_relation(
        repo,
        module_iri("src/stripe_gateway.cpp").as_str(),
        "dependsOn",
        module_iri("include/billing/stripe_gateway.hpp").as_str(),
    );
    assert_resolved_relation(
        repo,
        module_iri("src/ffi.c").as_str(),
        "dependsOn",
        module_iri("include/billing/ffi.h").as_str(),
    );

    // 2. Pure-virtual interface `gr:implements`
    let cpp_payment_gw = code_entity_iri("include/billing/gateway.hpp", "billing::PaymentGateway")
        .as_str()
        .to_string();
    let cpp_stripe_gw = code_entity_iri(
        "include/billing/stripe_gateway.hpp",
        "billing::StripeGateway",
    )
    .as_str()
    .to_string();
    assert_resolved_relation(repo, &cpp_stripe_gw, "implements", &cpp_payment_gw);

    // 3. Header/source pairing & C++ namespace method calls (`Resolved`)
    let cpp_ledger_hdr_type =
        code_entity_iri("include/billing/ledger.hpp", "billing::LedgerService")
            .as_str()
            .to_string();
    let cpp_record_charge =
        code_entity_iri("src/ledger.cpp", "billing::LedgerService::record_charge")
            .as_str()
            .to_string();
    let cpp_compute_fee = code_entity_iri(
        "src/ledger.cpp",
        "billing::LedgerService::compute_fee_cents",
    )
    .as_str()
    .to_string();
    let cpp_gateway_charge = code_entity_iri(
        "include/billing/gateway.hpp",
        "billing::PaymentGateway::charge",
    )
    .as_str()
    .to_string();
    let cpp_stripe_charge =
        code_entity_iri("src/stripe_gateway.cpp", "billing::StripeGateway::charge")
            .as_str()
            .to_string();

    assert_resolved_relation(repo, &cpp_record_charge, "dependsOn", &cpp_ledger_hdr_type);
    assert_resolved_relation(repo, &cpp_record_charge, "calls", &cpp_compute_fee);
    assert_resolved_relation(repo, &cpp_record_charge, "calls", &cpp_gateway_charge);

    // 4. `extern "C"` FFI contract & HTTP/SQLite Tier-2 contracts
    let ffi_decl = code_entity_iri("include/billing/ffi.h", "billing_ffi_charge")
        .as_str()
        .to_string();
    assert!(ask_actual(
        repo,
        &format!("<{ffi_decl}> gr:contractKey \"rpc:ffi.billing_ffi_charge\" ."),
    ));
    let http_handler = code_entity_iri("src/http_api.cpp", "billing::handle_post_charge")
        .as_str()
        .to_string();
    assert!(ask_actual(
        repo,
        &format!(
            "<{http_handler}> a gr:Endpoint ; gr:hasRole gr:HttpHandler ; gr:contractKey \"http:POST:/api/v1/charges\" ."
        ),
    ));
    assert!(ask_actual(
        repo,
        &format!(
            "<{cpp_record_charge}> gr:hasRole gr:Repository ; gr:contractKey \"sql:ledger_entries\" ."
        ),
    ));

    // 5. GoogleTest `gr:verifies`
    let gtest_record = code_entity_iri(
        "tests/ledger_test.cpp",
        "LedgerServiceTest::RecordsValidCharge",
    )
    .as_str()
    .to_string();
    let gtest_fee = code_entity_iri("tests/ledger_test.cpp", "LedgerFeeTest::ComputesFeeCents")
        .as_str()
        .to_string();
    assert!(ask_actual(
        repo,
        &format!("<{gtest_record}> gr:isTestEntity true ; gr:verifies <{cpp_record_charge}> ."),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{gtest_fee}> gr:isTestEntity true ; gr:verifies <{cpp_compute_fee}> ."),
    ));
    // Unused concrete method check: `StripeGateway::charge` exists in `src/stripe_gateway.cpp`.
    assert!(ask_actual(
        repo,
        &format!("<{cpp_stripe_charge}> a gr:Callable ."),
    ));

    // 6. Standard C/C++ headers must NOT pollute ExternalSymbol, while third-party packages DO.
    let ext_json = repo
        .run_grafr(&[
            "query",
            "--json",
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?ext WHERE { GRAPH <urn:grafr:graph:actual> { ?ext a gr:ExternalSymbol . } }",
        ])
        .assert_success()
        .stdout_json();
    let ext_iris: BTreeSet<String> = ext_json["results"]["bindings"]
        .as_array()
        .expect("bindings")
        .iter()
        .filter_map(|r| r["ext"]["value"].as_str().map(ToOwned::to_owned))
        .collect();

    for stdlib in ["stdio.h", "string", "memory", "vector"] {
        let forbidden = external_symbol_iri("c", stdlib, None).as_str().to_string();
        assert!(
            !ext_iris.contains(&forbidden),
            "C/C++ stdlib header {stdlib} must not pollute ExternalSymbol: {ext_iris:?}"
        );
    }
    for (eco, pkg) in [
        ("cmake", "OpenSSL"),
        ("cmake", "SQLite3"),
        ("cmake", "GTest"),
        ("c", "openssl/ssl.h"),
        ("c", "sqlite3.h"),
        ("c", "httplib.h"),
    ] {
        let expected = external_symbol_iri(eco, pkg, None).as_str().to_string();
        assert!(
            ext_iris.contains(&expected),
            "missing expected third-party ExternalSymbol {expected}: {ext_iris:?}"
        );
    }

    // 7. Parse-error recovery on malformed C++ file.
    repo.write_file(
        "src/wip_broken.cpp",
        "namespace billing {\nvoid broken_cpp(int x {\n    return;\n}\n}\n\nint recovered_cpp_fn() { return 7; }\n",
    );
    let reindex_json = repo
        .run_grafr(&["index", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(reindex_json["parse_error_modules"].as_u64(), Some(1));

    let mod_iri = module_iri("src/wip_broken.cpp").as_str().to_string();
    let rec_iri = code_entity_iri("src/wip_broken.cpp", "recovered_cpp_fn")
        .as_str()
        .to_string();
    assert!(ask_actual(
        repo,
        &format!("<{mod_iri}> gr:hasParseError true . <{rec_iri}> gr:qualifiedName ?qn ."),
    ));
}
