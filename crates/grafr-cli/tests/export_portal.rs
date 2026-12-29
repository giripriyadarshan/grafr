use std::fs;

use grafr_test_support::TestWorkspace;

fn setup_polyglot_repo(ws: &TestWorkspace) -> grafr_test_support::WorktreeHandle {
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"portal-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod orders;\n");
    repo.write_file(
        "src/orders.rs",
        concat!(
            "/// Submit order endpoint </script><script>alert(1)</script>\n",
            "#[axum::post(\"/api/v1/orders\")]\n",
            "pub async fn create_order(secret_internal_arg_8822: &str) -> bool {\n",
            "    let _sql = \"INSERT INTO orders (id) VALUES ($1)\";\n",
            "    let _body_secret = \"RAW_BODY_LITERAL_DO_NOT_LEAK_9911\";\n",
            "    !secret_internal_arg_8822.is_empty()\n",
            "}\n",
            "\n",
            "/// Read order details (reads .grafr/daemon.json with Authorization: Bearer example_tok at /home/dev/secret/path)\n",
            "#[axum::get(\"/api/v1/orders\")]\n",
            "pub async fn list_orders() -> Vec<String> {\n",
            "    let _sql = \"SELECT id FROM orders\";\n",
            "    Vec::new()\n",
            "}\n",
        ),
    );
    repo.write_file(
        "sql/schema.sql",
        "CREATE TABLE orders (\n    id TEXT PRIMARY KEY,\n    total_cents INTEGER NOT NULL\n);\n",
    );
    repo.write_file(
        "web/client.ts",
        "export async function fetchOrders(): Promise<Response> {\n  return fetch('/api/v1/orders');\n}\n",
    );
    repo.write_file(
        "tests/orders_test.rs",
        "use crate::orders::create_order;\n\n#[test]\nfn verifies_create_order() {\n    let _ = create_order(\"ok\");\n}\n",
    );

    repo.git_commit_all("initial polyglot repo");

    repo.run_grafr(&["init"]).assert_success();

    // Install a standing SHACL guardrail template.
    repo.run_grafr(&["shapes", "add-template", "no-circular-modules"])
        .assert_success();

    // Curate hierarchical SKOS Domain Concepts + Semantic Bindings.
    repo.write_file(
        ".grafr/vocabulary.ttl",
        concat!(
            "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
            "@prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n\n",
            "<urn:grafr:concept:commerce> a skos:Concept ;\n",
            "    gr:curationState \"curated\" ;\n",
            "    skos:definition \"Core e-commerce platform capabilities.\" ;\n",
            "    skos:prefLabel \"Commerce\" .\n\n",
            "<urn:grafr:concept:order-management> a skos:Concept ;\n",
            "    gr:curationState \"curated\" ;\n",
            "    skos:broader <urn:grafr:concept:commerce> ;\n",
            "    skos:definition \"Handles customer order creation and fulfillment.\" ;\n",
            "    skos:prefLabel \"Order Management\" .\n\n",
            "<urn:grafr:concept:storefront-ui> a skos:Concept ;\n",
            "    gr:curationState \"curated\" ;\n",
            "    skos:broader <urn:grafr:concept:commerce> ;\n",
            "    skos:definition \"Customer-facing storefront API integration.\" ;\n",
            "    skos:prefLabel \"Storefront UI\" .\n",
        ),
    );

    repo.write_file(
        ".grafr/semantic/src.trig",
        concat!(
            "@prefix gr: <https://grafr.dev/ontology/core#> .\n",
            "@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\n",
            "<urn:grafr:graph:semantic> {\n",
            "    <urn:grafr:binding:b001> a gr:SemanticBinding ;\n",
            "        gr:boundConcept <urn:grafr:concept:order-management> ;\n",
            "        gr:curationState \"curated\" ;\n",
            "        gr:driftState \"verified\" ;\n",
            "        gr:subjectEntity <urn:grafr:entity:src/orders.rs> ;\n",
            "        rdfs:comment \"Manages orders using Authorization: Bearer example_tok, .grafr/daemon.json, and /home/dev/secret/path.\" .\n",
            "}\n",
        ),
    );
    repo.write_file(
        ".grafr/semantic/web.trig",
        concat!(
            "@prefix gr: <https://grafr.dev/ontology/core#> .\n\n",
            "<urn:grafr:graph:semantic> {\n",
            "    <urn:grafr:binding:b002> a gr:SemanticBinding ;\n",
            "        gr:boundConcept <urn:grafr:concept:storefront-ui> ;\n",
            "        gr:curationState \"curated\" ;\n",
            "        gr:driftState \"verified\" ;\n",
            "        gr:subjectEntity <urn:grafr:entity:web/client.ts> .\n",
            "}\n",
        ),
    );

    repo.clone()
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
    let raw_js_expr = &html[start..start + end];
    serde_json::from_str(raw_js_expr)
        .unwrap_or_else(|e| panic!("embedded __GRAFR_STATIC_SNAPSHOT__ must be valid JSON ({e})"))
}

#[test]
fn export_html_directory_and_single_file_redacted_offline_on_polyglot_repo() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = setup_polyglot_repo(&ws);
    let host_root = repo.path().to_string_lossy().into_owned();
    let canonical_root = fs::canonicalize(repo.path())
        .expect("canonicalize repo")
        .to_string_lossy()
        .into_owned();

    // Stop any daemon started by `grafr init` and delete `.grafr/db` so we can prove
    // `--offline` neither spawns a daemon nor creates `.grafr/db/` or `LOCK`.
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    let db_dir = repo.grafr_dir().join("db");
    if db_dir.exists() {
        fs::remove_dir_all(&db_dir).expect("remove .grafr/db before offline test");
    }

    // 1. Directory bundle (`--offline`, non-redacted)
    let dir_out = repo.path().join("portal-dir");
    repo.run_grafr(&[
        "export",
        "html",
        "--out",
        dir_out.to_str().unwrap(),
        "--offline",
    ])
    .assert_success();

    assert!(
        !db_dir.exists(),
        "--offline export must not create .grafr/db/ or LOCK files"
    );
    assert!(
        !repo.grafr_dir().join("daemon.json").exists(),
        "--offline export must not spawn a daemon"
    );
    assert!(dir_out.join("index.html").is_file());
    assert!(dir_out.join("grafr-snapshot.json").is_file());
    assert!(dir_out.join("assets").is_dir());

    let dir_index_html = fs::read_to_string(dir_out.join("index.html")).expect("read index.html");
    assert!(
        dir_index_html.contains("./assets/"),
        "directory bundle index.html must rewrite /assets/ to ./assets/ for file:// compatibility"
    );
    assert!(
        !dir_index_html.contains("src=\"http://")
            && !dir_index_html.contains("src=\"https://")
            && !dir_index_html.contains("href=\"http://")
            && !dir_index_html.contains("href=\"https://"),
        "directory bundle must not reference external http(s) scripts or stylesheets"
    );
    let embedded_dir_snap = extract_inline_snapshot_json(&dir_index_html);
    assert_eq!(embedded_dir_snap["schema_version"], "1");
    assert_eq!(embedded_dir_snap["redacted"], false);

    let file_snap: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir_out.join("grafr-snapshot.json")).expect("read snapshot json"),
    )
    .expect("parse grafr-snapshot.json");
    assert_eq!(file_snap["schema_version"], "1");
    assert_eq!(file_snap["redacted"], false);
    assert!(
        !file_snap["source_snippets"]
            .as_object()
            .expect("source_snippets object")
            .is_empty(),
        "non-redacted export should include bounded source snippets"
    );
    assert!(
        file_snap["executive_summary"]["total_capabilities"]
            .as_u64()
            .unwrap_or(0)
            >= 3
    );
    assert!(
        file_snap["executive_summary"]["total_endpoints"]
            .as_u64()
            .unwrap_or(0)
            >= 2
    );
    assert!(
        !file_snap["data_access_matrix"]
            .as_array()
            .expect("data_access_matrix")
            .is_empty(),
        "expected Data Access Matrix entries for SQL `orders` table"
    );
    assert!(
        file_snap["vendor_footprint"]
            .as_array()
            .expect("vendor_footprint")
            .iter()
            .any(|v| v["package_key"].as_str().unwrap_or("").contains("axum")),
        "expected cargo:axum in vendor footprint"
    );
    assert!(
        !file_snap["guardrails"]
            .as_array()
            .expect("guardrails")
            .is_empty(),
        "expected SHACL guardrail summary"
    );

    // 2. Single-file redacted bundle (`--single-file --redact-source --offline`)
    let single_out = repo.path().join("portal-single.html");
    repo.run_grafr(&[
        "export",
        "html",
        "--out",
        single_out.to_str().unwrap(),
        "--single-file",
        "--redact-source",
        "--offline",
    ])
    .assert_success();

    let single_html = fs::read_to_string(&single_out).expect("read single-file HTML");
    let lower_html = single_html.to_ascii_lowercase();
    assert!(
        !lower_html.contains("<script src=")
            && !lower_html.contains("<script type=\"module\" crossorigin src="),
        "single-file HTML must contain zero external <script src=...> tags"
    );
    assert!(
        !lower_html.contains("<link rel=\"stylesheet\"")
            && !lower_html.contains("<link rel=\"modulepreload\""),
        "single-file HTML must contain zero external <link> stylesheet/modulepreload tags"
    );
    assert!(
        single_html.contains("<script type=\"importmap\">"),
        "single-file HTML must inline JS assets via <script type=\"importmap\">"
    );
    assert!(
        single_html.contains("data:text/javascript;base64,"),
        "importmap must inline JS modules as base64 data URLs"
    );
    assert!(
        single_html.contains("<style data-grafr-asset="),
        "single-file HTML must inline CSS into <style> tags"
    );

    // XSS escaping check: `</script><script>alert(1)</script>` in doc comment MUST be escaped!
    assert!(
        !single_html.contains("</script><script>alert(1)</script>"),
        "unescaped </script><script>alert(1)</script> breakout must NEVER appear in HTML"
    );
    assert!(
        single_html
            .contains("\\u003c/script\\u003e\\u003cscript\\u003ealert(1)\\u003c/script\\u003e"),
        "expected escaped XSS sequence inside embedded JSON snapshot"
    );

    // Strict `--redact-source` privacy assertions: zero raw body code, zero raw signatures, zero host paths!
    assert!(
        !single_html.contains("RAW_BODY_LITERAL_DO_NOT_LEAK_9911"),
        "raw function body snippet must NEVER appear in --redact-source HTML"
    );
    assert!(
        !single_html.contains("secret_internal_arg_8822"),
        "raw function signature parameter must NEVER appear in --redact-source HTML"
    );
    assert!(
        !single_html.contains(&host_root) && !single_html.contains(&canonical_root),
        "host workspace absolute path must NEVER appear in --redact-source HTML"
    );

    let redacted_snap = extract_inline_snapshot_json(&single_html);
    assert_eq!(redacted_snap["redacted"], true);
    assert!(
        redacted_snap["source_snippets"]
            .as_object()
            .expect("source_snippets object")
            .is_empty(),
        "source_snippets must be completely empty when --redact-source is enabled"
    );
    let redacted_snap_str = serde_json::to_string(&redacted_snap).expect("serialize snap");
    assert!(
        redacted_snap_str.contains("[redacted-bearer]")
            && redacted_snap_str.contains("[redacted-daemon-path]")
            && redacted_snap_str.contains("[redacted-path]"),
        "expected sanitized [redacted-*] placeholders in redacted snapshot: {redacted_snap_str}"
    );
    assert!(
        !redacted_snap_str.contains("example_tok")
            && !redacted_snap_str.contains("daemon.json")
            && !redacted_snap_str.contains("/home/dev/secret/path"),
        "raw bearer/daemon/home strings must be redacted from snapshot"
    );
}

#[test]
fn export_mermaid_svg_and_dossier_are_deterministic_and_redacted() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = setup_polyglot_repo(&ws);
    let host_root = repo.path().to_string_lossy().into_owned();
    let canonical_root = fs::canonicalize(repo.path())
        .expect("canonicalize repo")
        .to_string_lossy()
        .into_owned();

    // 1. Mermaid Level 1, 2, 3 + determinism + stdout `--out -`
    for level in ["1", "2", "3"] {
        let m1_path = repo.path().join(format!("arch-l{level}-1.mmd"));
        let m2_path = repo.path().join(format!("arch-l{level}-2.mmd"));
        repo.run_grafr(&[
            "export",
            "mermaid",
            "--level",
            level,
            "--lens",
            "domain",
            "--out",
            m1_path.to_str().unwrap(),
            "--offline",
        ])
        .assert_success();
        repo.run_grafr(&[
            "export",
            "mermaid",
            "--level",
            level,
            "--lens",
            "domain",
            "--out",
            m2_path.to_str().unwrap(),
            "--offline",
        ])
        .assert_success();

        let m1 = fs::read_to_string(&m1_path).expect("read mermaid 1");
        let m2 = fs::read_to_string(&m2_path).expect("read mermaid 2");
        assert_eq!(m1, m2, "Mermaid Level {level} output must be deterministic");
        assert!(
            m1.starts_with("flowchart TD\n"),
            "Mermaid must begin with `flowchart TD`:\n{m1}"
        );
        assert!(
            !m1.contains("<br") && !m1.contains("<script"),
            "Mermaid labels must contain zero raw HTML tags:\n{m1}"
        );
    }

    let stdout_mermaid = repo
        .run_grafr(&[
            "export",
            "mermaid",
            "--level",
            "1",
            "--lens",
            "role",
            "--out",
            "-",
            "--offline",
        ])
        .assert_success()
        .stdout
        .clone();
    assert!(stdout_mermaid.starts_with("flowchart TD\n"));

    // 2. SVG Level 1, 2, 3 + determinism
    for level in ["1", "2", "3"] {
        let s1_path = repo.path().join(format!("arch-l{level}-1.svg"));
        let s2_path = repo.path().join(format!("arch-l{level}-2.svg"));
        repo.run_grafr(&[
            "export",
            "svg",
            "--level",
            level,
            "--lens",
            "domain",
            "--out",
            s1_path.to_str().unwrap(),
            "--offline",
        ])
        .assert_success();
        repo.run_grafr(&[
            "export",
            "svg",
            "--level",
            level,
            "--lens",
            "domain",
            "--out",
            s2_path.to_str().unwrap(),
            "--offline",
        ])
        .assert_success();

        let s1 = fs::read_to_string(&s1_path).expect("read svg 1");
        let s2 = fs::read_to_string(&s2_path).expect("read svg 2");
        assert_eq!(s1, s2, "SVG Level {level} output must be deterministic");
        assert!(s1.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(s1.trim_end().ends_with("</svg>"));
        assert!(
            !s1.contains("https://") && !s1.contains("fonts.googleapis"),
            "SVG must be self-contained with zero external font/URL references"
        );
    }

    // 3. Architecture Dossier (`--redact-source --offline`)
    let dossier_path = repo.path().join("ARCHITECTURE.md");
    repo.run_grafr(&[
        "export",
        "dossier",
        "--out",
        dossier_path.to_str().unwrap(),
        "--redact-source",
        "--offline",
    ])
    .assert_success();
    let dossier = fs::read_to_string(&dossier_path).expect("read ARCHITECTURE.md");
    for heading in [
        "## Executive Overview & System Health",
        "## System Context Diagram (C4 Level 1)",
        "## Business Capabilities Catalog",
        "## Data Ownership & Access Matrix",
        "## External Integrations & Vendor Footprint",
        "## Standing Architectural Guardrails",
    ] {
        assert!(
            dossier.contains(heading),
            "Architecture Dossier missing section `{heading}`:\n{dossier}"
        );
    }
    assert!(dossier.contains("```mermaid\nflowchart TD\n"));
    assert!(dossier.contains("Order Management"));
    assert!(dossier.contains("Storefront UI"));
    assert!(dossier.contains("orders"));
    assert!(dossier.contains("cargo:axum"));
    assert!(
        !dossier.contains("RAW_BODY_LITERAL_DO_NOT_LEAK_9911"),
        "redacted dossier must not leak raw function body"
    );
    assert!(
        !dossier.contains("secret_internal_arg_8822"),
        "redacted dossier must not leak raw signature"
    );
    assert!(
        !dossier.contains(&host_root) && !dossier.contains(&canonical_root),
        "redacted dossier must not leak host workspace path"
    );
    assert!(
        !dossier.contains("example_tok")
            && !dossier.contains("daemon.json")
            && !dossier.contains("/home/dev/secret/path"),
        "redacted dossier must not leak raw bearer/daemon/home strings"
    );

    // Verify `--out -` stdout works for dossier as well
    let stdout_dossier = repo
        .run_grafr(&[
            "export",
            "dossier",
            "--out",
            "-",
            "--redact-source",
            "--offline",
        ])
        .assert_success()
        .stdout
        .clone();
    assert!(stdout_dossier.contains("## Executive Overview & System Health"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn export_non_offline_syncs_via_daemon_and_offline_never_contends_on_db_lock() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = setup_polyglot_repo(&ws);

    // Start the background daemon & verify `GET /api/v1/export/snapshot` authenticated loopback endpoint.
    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("daemon port") as u16;
    let launch_url = serve_json["url"].as_str().expect("launch URL");
    let token = launch_url.split_once("#token=").expect("#token=").1.trim();

    let client = reqwest::Client::new();
    let api_snap: serde_json::Value = client
        .get(format!(
            "http://127.0.0.1:{port}/api/v1/export/snapshot?redact_source=true"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET /api/v1/export/snapshot")
        .error_for_status()
        .expect("200 OK on export snapshot")
        .json()
        .await
        .expect("parse export snapshot JSON");
    assert_eq!(api_snap["schema_version"], "1");
    assert_eq!(api_snap["redacted"], true);
    assert!(
        api_snap["source_snippets"]
            .as_object()
            .expect("source_snippets")
            .is_empty()
    );

    // Non-`--offline` `grafr export` commands sync via the running daemon without contending on `.grafr/db/LOCK`.
    let daemon_portal = repo.path().join("daemon-portal");
    repo.run_grafr(&["export", "html", "--out", daemon_portal.to_str().unwrap()])
        .assert_success();
    assert!(daemon_portal.join("index.html").is_file());
    assert!(daemon_portal.join("grafr-snapshot.json").is_file());

    let daemon_dossier = repo.path().join("DAEMON_DOSSIER.md");
    repo.run_grafr(&[
        "export",
        "dossier",
        "--out",
        daemon_dossier.to_str().unwrap(),
        "--redact-source",
    ])
    .assert_success();
    assert!(
        fs::read_to_string(&daemon_dossier)
            .expect("read daemon dossier")
            .contains("## Executive Overview & System Health")
    );

    // Crucially: while the daemon is STILL holding `.grafr/db/LOCK`, `--offline` export must succeed!
    let offline_portal = repo.path().join("offline-while-daemon-running.html");
    repo.run_grafr(&[
        "export",
        "html",
        "--out",
        offline_portal.to_str().unwrap(),
        "--single-file",
        "--redact-source",
        "--offline",
    ])
    .assert_success();
    assert!(offline_portal.is_file());
}
