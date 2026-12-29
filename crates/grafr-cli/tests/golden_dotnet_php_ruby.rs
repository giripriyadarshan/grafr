use std::fs;
use std::path::{Path, PathBuf};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};
use grafr_test_support::{TestWorkspace, WorktreeHandle};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/polyglot_dotnet_php_ruby")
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
fn golden_dotnet_php_ruby_corpus_resolves_end_to_end() {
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
        "polyglot_dotnet_php_ruby fixture must have zero parse errors: {init_json}"
    );

    // 1. C# / .NET (`dotnet/`)
    let cs_sln = module_iri("dotnet/Acme.sln").as_str().to_string();
    let cs_api_proj = module_iri("dotnet/Acme.Api/Acme.Api.csproj")
        .as_str()
        .to_string();
    let cs_domain_proj = module_iri("dotnet/Acme.Billing/Acme.Billing.csproj")
        .as_str()
        .to_string();
    assert_resolved_relation(repo, &cs_sln, "dependsOn", &cs_api_proj);
    assert_resolved_relation(repo, &cs_api_proj, "dependsOn", &cs_domain_proj);

    for pkg in ["MassTransit", "Microsoft.EntityFrameworkCore", "xunit"] {
        let ext = external_symbol_iri("nuget", pkg, None).as_str().to_string();
        assert!(
            ask_actual(repo, &format!("<{ext}> a gr:ExternalSymbol .")),
            "expected NuGet ExternalSymbol {ext}"
        );
    }

    let cs_gateway_iface = code_entity_iri(
        "dotnet/Acme.Billing/IPaymentGateway.cs",
        "Acme.Billing.IPaymentGateway",
    )
    .as_str()
    .to_string();
    let cs_gateway_charge = code_entity_iri(
        "dotnet/Acme.Billing/IPaymentGateway.cs",
        "Acme.Billing.IPaymentGateway::Charge((string orderId, decimal amount))",
    )
    .as_str()
    .to_string();
    let cs_stripe = code_entity_iri(
        "dotnet/Acme.Billing/StripeGateway.cs",
        "Acme.Billing.StripeGateway",
    )
    .as_str()
    .to_string();
    let cs_stripe_charge = code_entity_iri(
        "dotnet/Acme.Billing/StripeGateway.cs",
        "Acme.Billing.StripeGateway::Charge((string orderId, decimal amount))",
    )
    .as_str()
    .to_string();
    let cs_settle = code_entity_iri(
        "dotnet/Acme.Billing/BillingDbContext.cs",
        "Acme.Billing.OrderBillingService::SettleOrder((string orderId, decimal amount))",
    )
    .as_str()
    .to_string();
    let cs_ctrl_settle = code_entity_iri(
        "dotnet/Acme.Api/Controllers/OrdersController.cs",
        "Acme.Api.Controllers.OrdersController::Settle((string id))",
    )
    .as_str()
    .to_string();
    let cs_order_table = code_entity_iri("dotnet/Acme.Billing/OrderEntity.cs", "table::orders")
        .as_str()
        .to_string();
    let cs_test = code_entity_iri(
        "dotnet/Acme.Tests/OrdersControllerTests.cs",
        "Acme.Tests.GatewayTests::StripeGatewayChargesPositiveAmount",
    )
    .as_str()
    .to_string();

    assert_resolved_relation(repo, &cs_stripe, "implements", &cs_gateway_iface);
    assert_resolved_relation(repo, &cs_ctrl_settle, "calls", &cs_settle);
    assert_resolved_relation(repo, &cs_settle, "calls", &cs_gateway_charge);
    assert!(ask_actual(
        repo,
        &format!(
            "<{cs_ctrl_settle}> a gr:Endpoint ; gr:hasRole gr:HttpHandler ; gr:contractKey \"http:POST:/api/orders/{{}}/settle\" ."
        ),
    ));
    assert!(ask_actual(
        repo,
        "?ep a gr:Endpoint ; gr:repoPath \"dotnet/Acme.Api/Program.cs\" ; gr:contractKey \"http:GET:/api/health\" .",
    ));
    assert!(ask_actual(
        repo,
        "?ep a gr:Endpoint ; gr:repoPath \"dotnet/Acme.Api/Program.cs\" ; gr:contractKey \"http:POST:/api/orders/quick\" .",
    ));
    assert!(ask_actual(
        repo,
        &format!("<{cs_order_table}> a gr:DataStore ."),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{cs_settle}> gr:writesTo <{cs_order_table}> ."),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{cs_test}> gr:isTestEntity true ; gr:verifies <{cs_stripe_charge}> ."),
    ));

    // 2. PHP (`php/`)
    for pkg in ["laravel/framework", "symfony/routing", "phpunit/phpunit"] {
        let ext = external_symbol_iri("composer", pkg, None)
            .as_str()
            .to_string();
        assert!(
            ask_actual(repo, &format!("<{ext}> a gr:ExternalSymbol .")),
            "expected Composer ExternalSymbol {ext}"
        );
    }

    let php_ledger_record = code_entity_iri(
        "php/app/Billing/LedgerService.php",
        r"App\Billing\LedgerService::record",
    )
    .as_str()
    .to_string();
    let php_invoice = code_entity_iri(
        "php/app/Billing/InvoiceService.php",
        r"App\Billing\InvoiceService",
    )
    .as_str()
    .to_string();
    let php_invoice_finalize = code_entity_iri(
        "php/app/Billing/InvoiceService.php",
        r"App\Billing\InvoiceService::finalize",
    )
    .as_str()
    .to_string();
    let php_auditable = code_entity_iri("php/app/Traits/Auditable.php", r"App\Traits\Auditable")
        .as_str()
        .to_string();
    let php_ctrl_store = code_entity_iri(
        "php/app/Http/Controllers/OrderController.php",
        r"App\Http\Controllers\OrderController::store",
    )
    .as_str()
    .to_string();
    let php_order_table = code_entity_iri("php/app/Models/Order.php", "table::orders")
        .as_str()
        .to_string();
    let php_test = code_entity_iri(
        "php/tests/OrderControllerTest.php",
        r"Tests\OrderControllerTest::testFinalizesInvoice",
    )
    .as_str()
    .to_string();

    assert_resolved_relation(repo, &php_invoice, "implements", &php_auditable);
    assert_resolved_relation(repo, &php_invoice_finalize, "calls", &php_ledger_record);
    assert_resolved_relation(repo, &php_ctrl_store, "calls", &php_invoice_finalize);
    assert!(ask_actual(
        repo,
        "?ep a gr:Endpoint ; gr:repoPath \"php/routes/api.php\" ; gr:contractKey \"http:POST:/api/v1/orders\" ; gr:hasRole gr:HttpHandler .",
    ));
    assert!(ask_actual(
        repo,
        &format!(
            "<{php_ctrl_store}> a gr:Endpoint ; gr:contractKey \"http:POST:/api/orders\" ; gr:writesTo <{php_order_table}> ."
        ),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{php_order_table}> a gr:DataStore ."),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{php_test}> gr:isTestEntity true ; gr:verifies <{php_invoice_finalize}> ."),
    ));

    // 3. Ruby (`ruby/`)
    for gem in ["rails", "sidekiq", "rspec-rails"] {
        let ext = external_symbol_iri("rubygems", gem, None)
            .as_str()
            .to_string();
        assert!(
            ask_actual(repo, &format!("<{ext}> a gr:ExternalSymbol .")),
            "expected RubyGems ExternalSymbol {ext}"
        );
    }

    let rb_auditable = code_entity_iri("ruby/lib/auditable.rb", "Auditable")
        .as_str()
        .to_string();
    let rb_refund = code_entity_iri(
        "ruby/app/services/billing/refund_service.rb",
        "Billing::RefundService",
    )
    .as_str()
    .to_string();
    let rb_refund_call = code_entity_iri(
        "ruby/app/services/billing/refund_service.rb",
        "Billing::RefundService::call",
    )
    .as_str()
    .to_string();
    let rb_checkout_refund = code_entity_iri(
        "ruby/app/services/billing/checkout_service.rb",
        "Billing::CheckoutService::refund_order",
    )
    .as_str()
    .to_string();
    let rb_order_table = code_entity_iri("ruby/app/models/order.rb", "table::orders")
        .as_str()
        .to_string();
    let rb_receipt_job = code_entity_iri("ruby/app/jobs/receipt_job.rb", "ReceiptJob")
        .as_str()
        .to_string();
    let rb_spec_mod = module_iri("ruby/spec/services/billing/refund_service_spec.rb")
        .as_str()
        .to_string();

    assert_resolved_relation(repo, &rb_refund, "implements", &rb_auditable);
    assert_resolved_relation(repo, &rb_checkout_refund, "calls", &rb_refund_call);
    assert!(ask_actual(
        repo,
        "?ep a gr:Endpoint ; gr:repoPath \"ruby/config/routes.rb\" ; gr:contractKey \"http:POST:/api/refunds\" .",
    ));
    assert!(ask_actual(
        repo,
        &format!("<{rb_order_table}> a gr:DataStore ."),
    ));
    assert!(ask_actual(
        repo,
        &format!(
            "<{rb_refund_call}> gr:readsFrom <{rb_order_table}> ; gr:publishesTo <{rb_receipt_job}> ."
        ),
    ));
    assert!(ask_actual(
        repo,
        &format!("<{rb_spec_mod}> gr:isTestEntity true ; gr:verifies <{rb_refund}> ."),
    ));

    // 4. Parse-error recovery for C#, PHP, and Ruby.
    repo.write_file(
        "dotnet/Acme.Billing/WipBroken.cs",
        "namespace Acme.Billing;\npublic class BrokenClass {\n    public void Broken( {\n}\npublic class RecoveredCs {\n    public int Ok() => 1;\n}\n",
    );
    repo.write_file(
        "php/app/Billing/WipBroken.php",
        "<?php\nnamespace App\\Billing;\nfunction broken_php( {\n}\nclass RecoveredPhp {\n    public function ok(): int { return 1; }\n}\n",
    );
    repo.write_file(
        "ruby/lib/wip_broken.rb",
        "class BrokenRb\n  def incomplete(\n\nclass RecoveredRb\n  def ok\n    1\n  end\nend\n",
    );

    let reindex_json = repo
        .run_grafr(&["index", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(
        reindex_json["parse_error_modules"].as_u64(),
        Some(3),
        "expected 3 parse-error modules for malformed C#/PHP/Ruby WIP files: {reindex_json}"
    );

    for (rel, qname) in [
        (
            "dotnet/Acme.Billing/WipBroken.cs",
            "Acme.Billing.RecoveredCs",
        ),
        ("php/app/Billing/WipBroken.php", r"App\Billing\RecoveredPhp"),
        ("ruby/lib/wip_broken.rb", "RecoveredRb"),
    ] {
        let mod_iri = module_iri(rel).as_str().to_string();
        let ent_iri = code_entity_iri(rel, qname).as_str().to_string();
        assert!(
            ask_actual(
                repo,
                &format!("<{mod_iri}> gr:hasParseError true . <{ent_iri}> gr:qualifiedName ?qn ."),
            ),
            "expected recovered entity {ent_iri} in parse-error module {mod_iri}"
        );
    }
}
