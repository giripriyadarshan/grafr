use std::io::{Read, Write};
use std::net::TcpStream;

use grafr_test_support::TestWorkspace;

fn send_raw_http_request(port: u16, raw_request: &str) -> String {
    let mut stream =
        TcpStream::connect(("127.0.0.1", port)).expect("connect loopback daemon TCP port");
    stream
        .write_all(raw_request.as_bytes())
        .expect("write raw HTTP request");
    stream.flush().expect("flush raw HTTP request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read raw HTTP response");
    response
}

fn parse_raw_http_status(raw_response: &str) -> u16 {
    let first_line = raw_response.lines().next().unwrap_or("");
    first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("malformed HTTP status line: {first_line}"))
        .parse::<u16>()
        .unwrap_or_else(|e| panic!("invalid HTTP status code in '{first_line}': {e}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_cli_bootstraps_studio_url_enforces_host_origin_403_dual_auth_401_and_httponly_cookie_session()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"auth-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn ping() -> &'static str { \"pong\" }\n");

    // 1. `grafr serve --no-open --json` scaffolds if needed, ensures daemon is running, and emits `#token=...` URL.
    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();

    let port = serve_json["port"].as_u64().expect("serve port") as u16;
    let pid = serve_json["pid"].as_u64().expect("serve pid") as u32;
    let launch_url = serve_json["url"].as_str().expect("serve launch url");
    assert!(grafr_test_support::is_grafr_process_alive(pid));

    let daemon_meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let daemon_token = daemon_meta["token"].as_str().expect("daemon token");
    assert_eq!(
        launch_url,
        format!("http://127.0.0.1:{port}/#token={daemon_token}")
    );

    // 2. Host & Origin DNS-rebinding / CSRF hardening -> strictly 403 Forbidden!
    let missing_host =
        send_raw_http_request(port, "GET /health HTTP/1.1\r\nConnection: close\r\n\r\n");
    assert_eq!(
        parse_raw_http_status(&missing_host),
        403,
        "missing Host header must return 403 Forbidden:\n{missing_host}"
    );

    let evil_host = send_raw_http_request(
        port,
        &format!(
            "GET /api/v1/auth/session HTTP/1.1\r\nHost: attacker.dns-rebind.test:{port}\r\nAuthorization: Bearer {daemon_token}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert_eq!(
        parse_raw_http_status(&evil_host),
        403,
        "non-loopback Host header must return 403 Forbidden even with valid Bearer token:\n{evil_host}"
    );

    let plus_port_host = send_raw_http_request(
        port,
        &format!(
            "GET /health HTTP/1.1\r\nHost: 127.0.0.1:+{port}\r\nAuthorization: Bearer {daemon_token}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert_eq!(
        parse_raw_http_status(&plus_port_host),
        403,
        "Host header with '+<port>' must return 403 Forbidden:\n{plus_port_host}"
    );

    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");

    for bad_origin in ["https://evil.example", "http://attacker.local:7878", "null"] {
        let res = client
            .post(format!("{base}/api/v1/auth/session"))
            .header("Origin", bad_origin)
            .json(&serde_json::json!({ "token": daemon_token }))
            .send()
            .await
            .expect("POST session with bad Origin");
        assert_eq!(
            res.status(),
            reqwest::StatusCode::FORBIDDEN,
            "Origin '{bad_origin}' must immediately return 403 Forbidden"
        );

        let mcp_res = client
            .post(format!("{base}/mcp"))
            .header("Origin", bad_origin)
            .bearer_auth(daemon_token)
            .send()
            .await
            .expect("POST /mcp with bad Origin");
        assert_eq!(
            mcp_res.status(),
            reqwest::StatusCode::FORBIDDEN,
            "/mcp with Origin '{bad_origin}' must return 403 Forbidden"
        );
    }

    // Valid loopback Host variants (`localhost`, `[::1]`, `127.0.0.1`) pass Host validation.
    let localhost_probe = send_raw_http_request(
        port,
        &format!(
            "GET /health HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: http://localhost:{port}\r\nAuthorization: Bearer {daemon_token}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert_eq!(parse_raw_http_status(&localhost_probe), 200);

    let ipv6_loopback_probe = send_raw_http_request(
        port,
        &format!(
            "GET /health HTTP/1.1\r\nHost: [::1]:{port}\r\nOrigin: http://[::1]:{port}\r\nAuthorization: Bearer {daemon_token}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert_eq!(parse_raw_http_status(&ipv6_loopback_probe), 200);

    // 3. Unauthenticated browser navigation to `GET /` serves the HTML bootstrap shell (200 OK),
    // while `/health`, `/api/v1/*`, `/mcp`, and `/api/v1/events` strictly return 401 Unauthorized.
    let html_res = client
        .get(format!("{base}/"))
        .header("Accept", "text/html,application/xhtml+xml")
        .send()
        .await
        .expect("GET / HTML shell");
    assert_eq!(html_res.status(), reqwest::StatusCode::OK);
    let content_type = html_res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.contains("text/html"),
        "expected text/html content-type on GET /, got '{content_type}'"
    );
    let html_body = html_res.text().await.expect("read HTML body");
    assert!(html_body.to_ascii_lowercase().contains("<!doctype html>"));

    for protected_path in [
        "/health",
        "/health/live",
        "/api/v1/auth/session",
        "/api/v1/graph/hierarchy",
        "/api/v1/events",
    ] {
        let unauth = client
            .get(format!("{base}{protected_path}"))
            .send()
            .await
            .expect("GET protected endpoint without auth");
        assert_eq!(
            unauth.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "unauthenticated GET {protected_path} must return 401 Unauthorized"
        );
    }

    let unauth_mcp = client
        .post(format!("{base}/mcp"))
        .send()
        .await
        .expect("POST /mcp without auth");
    assert_eq!(unauth_mcp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Invalid token on POST /api/v1/auth/session returns 401 Unauthorized.
    let bad_exchange = client
        .post(format!("{base}/api/v1/auth/session"))
        .header("Origin", &base)
        .json(&serde_json::json!({ "token": "invalid-token" }))
        .send()
        .await
        .expect("POST /api/v1/auth/session with wrong token");
    assert_eq!(bad_exchange.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 4. Valid token exchange via POST /api/v1/auth/session sets `HttpOnly; SameSite=Strict` cookie
    // and authenticates subsequent REST & /health requests without `Authorization: Bearer`!
    let exchange_res = client
        .post(format!("{base}/api/v1/auth/session"))
        .header("Origin", &base)
        .json(&serde_json::json!({ "token": daemon_token }))
        .send()
        .await
        .expect("POST /api/v1/auth/session with valid token");
    assert_eq!(exchange_res.status(), reqwest::StatusCode::OK);

    let set_cookie = exchange_res
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header on session bootstrap")
        .to_string();
    let set_cookie_lower = set_cookie.to_ascii_lowercase();
    assert!(
        set_cookie.starts_with(&format!("grafr_session={daemon_token};")),
        "expected grafr_session cookie, got: {set_cookie}"
    );
    assert!(
        set_cookie_lower.contains("httponly"),
        "session cookie must carry HttpOnly attribute: {set_cookie}"
    );
    assert!(
        set_cookie_lower.contains("samesite=strict"),
        "session cookie must carry SameSite=Strict attribute: {set_cookie}"
    );
    assert!(
        set_cookie_lower.contains("path=/"),
        "session cookie must carry Path=/ attribute: {set_cookie}"
    );

    let session_body: serde_json::Value = exchange_res.json().await.expect("session JSON");
    assert_eq!(session_body["authenticated"], true);
    assert_eq!(session_body["port"], port);

    let cookie_pair = format!("grafr_session={daemon_token}");
    let cookie_session_check = client
        .get(format!("{base}/api/v1/auth/session"))
        .header(reqwest::header::COOKIE, &cookie_pair)
        .send()
        .await
        .expect("GET /api/v1/auth/session via cookie");
    assert_eq!(cookie_session_check.status(), reqwest::StatusCode::OK);
    let check_json: serde_json::Value = cookie_session_check.json().await.unwrap();
    assert_eq!(check_json["authenticated"], true);

    let cookie_health = client
        .get(format!("{base}/health"))
        .header(reqwest::header::COOKIE, &cookie_pair)
        .send()
        .await
        .expect("GET /health via cookie");
    assert_eq!(cookie_health.status(), reqwest::StatusCode::OK);

    // Cookie authentication also authorizes `/mcp` Streamable HTTP requests, while missing `/assets/*` returns 404.
    let cookie_mcp = client
        .post(format!("{base}/mcp"))
        .header(reqwest::header::COOKIE, &cookie_pair)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"cookie-probe","version":"0.1.0"}}}"#)
        .send()
        .await
        .expect("POST /mcp via cookie");
    assert_eq!(cookie_mcp.status(), reqwest::StatusCode::OK);

    let missing_asset = client
        .get(format!("{base}/assets/nonexistent.js"))
        .send()
        .await
        .expect("GET missing /assets/*");
    assert_eq!(missing_asset.status(), reqwest::StatusCode::NOT_FOUND);

    // DELETE /api/v1/auth/session clears the session cookie.
    let logout_res = client
        .delete(format!("{base}/api/v1/auth/session"))
        .header("Origin", &base)
        .header(reqwest::header::COOKIE, &cookie_pair)
        .send()
        .await
        .expect("DELETE /api/v1/auth/session");
    assert_eq!(logout_res.status(), reqwest::StatusCode::OK);
    let clear_cookie = logout_res
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header clearing grafr_session");
    assert!(
        clear_cookie.starts_with("grafr_session=;"),
        "expected cleared grafr_session cookie, got: {clear_cookie}"
    );
    assert!(clear_cookie.to_ascii_lowercase().contains("max-age=0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hierarchy_endpoint_serves_three_c4_levels_lenses_filters_live_badges_and_strict_under_150_cap()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"c4-polyglot\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nsqlx = \"0.8\"\n",
    );
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod audit;\npub mod billing;\npub mod telemetry;\n",
    );
    repo.write_file(
        "src/telemetry/mod.rs",
        "pub fn log_event(event: &str) {\n    let _ = event;\n}\n",
    );
    repo.write_file(
        "src/audit/mod.rs",
        "pub struct AuditNotifier;\n\nimpl AuditNotifier {\n    pub fn audit_notify(&self, order_id: &str) {\n        let _ = order_id;\n    }\n}\n",
    );
    repo.write_file(
        "src/billing/mod.rs",
        "use crate::telemetry::log_event;\n\npub async fn charge_order(order_id: &str, cents: u64) -> bool {\n    log_event(\"charging\");\n    let _q = sqlx::query(\"INSERT INTO orders (id, cents) VALUES ($1, $2)\");\n    !order_id.is_empty() && cents > 0\n}\n",
    );
    repo.write_file(
        "src/api/mod.rs",
        "use axum::{Router, routing::post};\nuse crate::billing::charge_order;\nuse crate::telemetry::log_event;\n\npub async fn create_order<N>(order_id: &str, notifier: &N) -> bool {\n    log_event(\"create_order\");\n    notifier.audit_notify(order_id);\n    charge_order(order_id, 1500).await\n}\n\npub fn router() -> Router {\n    Router::new().route(\"/api/orders\", post(create_order))\n}\n",
    );
    repo.write_file(
        "web/client.ts",
        "export async function submitOrder(orderId: string): Promise<Response> {\n  return fetch(\"/api/orders\", { method: \"POST\", body: orderId });\n}\n",
    );
    repo.write_file(
        "db/schema.sql",
        "CREATE TABLE orders (\n    id TEXT PRIMARY KEY,\n    cents BIGINT NOT NULL\n);\n",
    );

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token");
    let base = format!("http://127.0.0.1:{port}");

    // Seed Curated concept + binding on `create_order` & `charge_order`, and Inferred concept + binding on `submitOrder`.
    // Fetch current fingerprint of `create_order` so `create_order` is `verified` while `charge_order` gets a stale fingerprint (`drifted`)!
    let fp_query = repo
        .run_grafr(&[
            "query",
            "--json",
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?fp WHERE { GRAPH <urn:grafr:graph:actual> { <urn:grafr:entity:src/api/mod.rs#create_order> gr:interfaceFingerprint ?fp } }",
        ])
        .assert_success()
        .stdout_json();
    let create_order_fp = fp_query["results"]["bindings"][0]["fp"]["value"]
        .as_str()
        .expect("create_order interfaceFingerprint");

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
                    <urn:grafr:concept:orders> a skos:Concept ;
                        skos:prefLabel "Order Management" ;
                        gr:curationState "curated" .
                    <urn:grafr:concept:web-checkout> a skos:Concept ;
                        skos:prefLabel "Web Checkout" ;
                        gr:curationState "inferred" .
                }}
                GRAPH <urn:grafr:graph:semantic> {{
                    <urn:grafr:binding:b_create_order> a gr:SemanticBinding ;
                        gr:subjectEntity <urn:grafr:entity:src/api/mod.rs#create_order> ;
                        gr:boundConcept <urn:grafr:concept:orders> ;
                        gr:interfaceFingerprint "{create_order_fp}" ;
                        gr:curationState "curated" ;
                        gr:driftState "verified" .
                    <urn:grafr:binding:b_charge_order> a gr:SemanticBinding ;
                        gr:subjectEntity <urn:grafr:entity:src/billing/mod.rs#charge_order> ;
                        gr:boundConcept <urn:grafr:concept:orders> ;
                        gr:interfaceFingerprint "blake3:stale-prior-contract" ;
                        gr:curationState "curated" ;
                        gr:driftState "drifted" .
                    <urn:grafr:binding:b_submit_order> a gr:SemanticBinding ;
                        gr:subjectEntity <urn:grafr:entity:web/client.ts#submitOrder> ;
                        gr:boundConcept <urn:grafr:concept:web-checkout> ;
                        gr:interfaceFingerprint "blake3:inferred-fp" ;
                        gr:curationState "inferred" ;
                        gr:driftState "verified" .
                }}
            }}
            "#
        ),
    ])
    .assert_success();

    // Add an active ForbidRelation (currently violated: `src/api/mod.rs` calls `src/billing/mod.rs`)
    // plus a SHACL forbid-dependency rule so `create_order` / `src/api/mod.rs` triggers both `pending_change` and `gate_failed`!
    repo.run_grafr(&[
        "plan",
        "add",
        "forbid-relation",
        "--from",
        "src/api/mod.rs",
        "--to",
        "src/billing/mod.rs",
        "--kind",
        "calls",
    ])
    .assert_success();
    repo.run_grafr(&[
        "shapes",
        "add-template",
        "forbid-dependency",
        "--from",
        "src/api/mod.rs",
        "--to",
        "src/billing/mod.rs",
    ])
    .assert_success();

    let client = reqwest::Client::new();
    let cookie = format!("grafr_session={token}");

    // 1. Level 1 (`?level=1&lens=domain`): DomainConcept clusters + synthetic Unmapped clusters + rollup badges.
    let l1_res = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=domain"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .expect("GET L1 hierarchy");
    assert_eq!(l1_res.status(), reqwest::StatusCode::OK);
    let l1: serde_json::Value = l1_res.json().await.expect("L1 JSON");
    assert_eq!(l1["level"], 1);
    let l1_nodes = l1["nodes"].as_array().expect("L1 nodes");
    let l1_edges = l1["edges"].as_array().expect("L1 edges");
    assert!(l1_nodes.len() + l1_edges.len() < 150);

    let orders_cluster = l1_nodes
        .iter()
        .find(|n| n["id"] == "urn:grafr:concept:orders")
        .expect("orders DomainConcept cluster in L1");
    let orders_badges: Vec<&str> = orders_cluster["badges"]
        .as_array()
        .expect("badges array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for expected_badge in ["curated", "drifted", "pending_change", "gate_failed"] {
        assert!(
            orders_badges.contains(&expected_badge),
            "expected '{expected_badge}' badge on orders cluster, got {orders_badges:?}"
        );
    }

    let web_cluster = l1_nodes
        .iter()
        .find(|n| n["id"] == "urn:grafr:concept:web-checkout")
        .expect("web-checkout DomainConcept cluster in L1");
    let web_badges: Vec<&str> = web_cluster["badges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(web_badges.contains(&"inferred"));

    assert!(
        l1_nodes.iter().any(|n| n["kind"] == "unmapped_cluster"),
        "expected synthetic Unmapped cluster for unbound entities in L1, got {l1_nodes:?}"
    );
    assert!(
        l1_edges.iter().any(|e| e["kind"] == "communicates_via"),
        "expected cross-cluster ContractLink edge in L1, got {l1_edges:?}"
    );

    // 2. Role & Contract lenses at Level 1.
    let role_l1: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=role"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let role_ids: Vec<&str> = role_l1["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(
        role_ids.iter().any(|id| id.contains("HttpHandler")),
        "expected HttpHandler role cluster under lens=role, got {role_ids:?}"
    );

    let contract_l1: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=1&lens=contract"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        contract_l1["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "communicates_via"),
        "expected communicates_via edges under lens=contract"
    );

    // 3. Level 2 (`?level=2`): Modules & ExternalPackages, utility filtering (`include_utilities`), and `parent` drill-down.
    let l2_default: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=2"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let l2_default_ids: Vec<&str> = l2_default["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(l2_default_ids.contains(&"urn:grafr:entity:src/api/mod.rs"));
    assert!(l2_default_ids.contains(&"urn:grafr:entity:src/billing/mod.rs"));
    assert!(
        l2_default_ids
            .iter()
            .any(|id| id.starts_with("urn:grafr:ext:cargo:")),
        "expected ExternalSymbol package node in L2, got {l2_default_ids:?}"
    );
    assert!(
        !l2_default_ids.contains(&"urn:grafr:entity:src/telemetry/mod.rs"),
        "utility telemetry module should be hidden by default when include_utilities=false, got {l2_default_ids:?}"
    );

    let l2_with_utils: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=2&include_utilities=true"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let l2_util_ids: Vec<&str> = l2_with_utils["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(
        l2_util_ids.contains(&"urn:grafr:entity:src/telemetry/mod.rs"),
        "utility telemetry module must appear when include_utilities=true"
    );

    let l2_scoped: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=2&parent=urn:grafr:concept:orders"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let l2_scoped_ids: Vec<&str> = l2_scoped["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(l2_scoped_ids.contains(&"urn:grafr:entity:src/api/mod.rs"));
    assert!(l2_scoped_ids.contains(&"urn:grafr:entity:src/billing/mod.rs"));
    assert!(
        !l2_scoped_ids.contains(&"urn:grafr:entity:src/audit/mod.rs"),
        "unrelated unbound audit module should not appear in orders L2 drill-down when include_heuristic=false"
    );

    // 4. Level 3 (`?level=3&parent=urn:grafr:entity:src/api/mod.rs`): CodeEntity drill-down & `include_heuristic`.
    let l3_resolved: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=3&parent=urn:grafr:entity:src/api/mod.rs"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let l3_nodes = l3_resolved["nodes"].as_array().unwrap();
    let l3_edges = l3_resolved["edges"].as_array().unwrap();
    let create_node = l3_nodes
        .iter()
        .find(|n| n["id"] == "urn:grafr:entity:src/api/mod.rs#create_order")
        .expect("create_order node in L3");
    assert!(!create_node["signature"].as_str().unwrap_or("").is_empty());
    let create_badges: Vec<&str> = create_node["badges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(create_badges.contains(&"curated"));
    assert!(create_badges.contains(&"pending_change"));
    assert!(create_badges.contains(&"gate_failed"));

    assert!(
        !l3_edges.iter().any(|e| e["confidence"] == "heuristic"),
        "heuristic edges must be hidden by default when include_heuristic=false"
    );

    let l3_with_heuristic: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=3&parent=urn:grafr:entity:src/api/mod.rs&include_heuristic=true"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        l3_with_heuristic["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["confidence"] == "heuristic"
                && e["target"] == "urn:grafr:entity:src/audit/mod.rs#AuditNotifier::audit_notify"),
        "expected heuristic edge to AuditNotifier::audit_notify when include_heuristic=true, got {:?}",
        l3_with_heuristic["edges"]
    );

    // 5. Hard `<150` visible-items cap on a >220-entity/edge repository fixture!
    let mut bulk_rs = String::new();
    for i in 0..120 {
        if i + 1 < 120 {
            bulk_rs.push_str(&format!(
                "pub fn step_{i:03}(x: u64) -> u64 {{ step_{next:03}(x + 1) }}\n",
                next = i + 1
            ));
        } else {
            bulk_rs.push_str(&format!("pub fn step_{i:03}(x: u64) -> u64 {{ x + 1 }}\n"));
        }
    }
    repo.write_file("src/bulk.rs", bulk_rs);
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod audit;\npub mod billing;\npub mod bulk;\npub mod telemetry;\n",
    );
    repo.run_grafr(&["index"]).assert_success();

    let capped_first: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=3&parent=urn:grafr:entity:src/bulk.rs"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let capped_second: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=3&parent=urn:grafr:entity:src/bulk.rs"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let c_nodes = capped_first["nodes"].as_array().unwrap();
    let c_edges = capped_first["edges"].as_array().unwrap();
    assert!(
        c_nodes.len() < 150 && c_nodes.len() + c_edges.len() < 150,
        "total visible items must be strictly < 150, got {} nodes + {} edges = {}",
        c_nodes.len(),
        c_edges.len(),
        c_nodes.len() + c_edges.len()
    );
    assert_eq!(capped_first["truncated"], true);
    assert!(
        capped_first["hidden_node_count"].as_u64().unwrap_or(0)
            + capped_first["hidden_edge_count"].as_u64().unwrap_or(0)
            > 0,
        "expected non-zero hidden counts when >220 items are truncated"
    );
    assert_eq!(
        capped_first, capped_second,
        "truncated <150 C4 slice must be 100% deterministic across repeated requests"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neighborhood_endpoint_returns_1_to_2_hop_structural_contract_semantic_plan_and_shacl_diagnostics()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"neighborhood-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nsqlx = \"0.8\"\n",
    );
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod repo_db;\npub mod service;\n",
    );
    repo.write_file(
        "src/repo_db.rs",
        "pub async fn insert_invoice(id: &str) -> bool {\n    let _q = sqlx::query(\"INSERT INTO invoices (id) VALUES ($1)\");\n    !id.is_empty()\n}\n",
    );
    repo.write_file(
        "src/service.rs",
        "use crate::repo_db::insert_invoice;\n\npub async fn bill_customer(id: &str) -> bool {\n    insert_invoice(id).await\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use axum::{Router, routing::post};\nuse crate::service::bill_customer;\n\npub async fn invoice_endpoint(id: &str) -> bool {\n    bill_customer(id).await\n}\n\npub fn app() -> Router {\n    Router::new().route(\"/api/invoices\", post(invoice_endpoint))\n}\n",
    );
    repo.write_file(
        "web/invoices.ts",
        "export async function createInvoice(id: string) {\n  return fetch(\"/api/invoices\", { method: \"POST\", body: id });\n}\n",
    );
    repo.write_file(
        "db/invoices.sql",
        "CREATE TABLE invoices (id TEXT PRIMARY KEY);\n",
    );

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token");
    let base = format!("http://127.0.0.1:{port}");

    // Seed an Inferred concept/binding on `bill_customer`, require public endpoints to have a Curated
    // DomainConcept (so `invoice_endpoint` triggers a SHACL violation!), and add an IntentSpec on `bill_customer`.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:invoicing> a skos:Concept ;
                    skos:prefLabel "Invoicing" ;
                    gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:b_bill> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/service.rs#bill_customer> ;
                    gr:boundConcept <urn:grafr:concept:invoicing> ;
                    gr:interfaceFingerprint "blake3:stale" ;
                    gr:curationState "inferred" ;
                    gr:driftState "drifted" .
            }
        }
        "#,
    ])
    .assert_success();

    repo.run_grafr(&["shapes", "add-template", "require-endpoint-concept"])
        .assert_success();
    repo.run_grafr(&[
        "plan",
        "add",
        "intent-spec",
        "--target",
        "urn:grafr:entity:src/service.rs#bill_customer",
        "--prompt",
        "Emit invoice audit event after persisting invoice row.",
    ])
    .assert_success();

    let client = reqwest::Client::new();

    // 1-hop neighborhood around `invoice_endpoint` (default hops=1): reaches `bill_customer` and `web/invoices.ts#createInvoice`
    // (via cross-language ContractLink), but NOT 2-hop `insert_invoice` or 3-hop `db/invoices.sql#invoices`!
    let hop1_res = client
        .get(format!(
            "{base}/api/v1/graph/neighborhood?iri={}",
            "urn:grafr:entity:src/api.rs%23invoice_endpoint"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET 1-hop neighborhood");
    assert_eq!(hop1_res.status(), reqwest::StatusCode::OK);
    let hop1: serde_json::Value = hop1_res.json().await.expect("1-hop JSON");
    assert_eq!(hop1["hops"], 1);

    let hop1_entities = hop1["entities"].as_array().expect("entities array");
    let hop1_iris: Vec<&str> = hop1_entities
        .iter()
        .filter_map(|e| e["entity_iri"].as_str())
        .collect();
    assert!(hop1_iris.contains(&"urn:grafr:entity:src/api.rs#invoice_endpoint"));
    assert!(hop1_iris.contains(&"urn:grafr:entity:src/service.rs#bill_customer"));
    assert!(
        hop1_iris.contains(&"urn:grafr:entity:web/invoices.ts#createInvoice"),
        "expected cross-language HTTP ContractLink neighbor in 1-hop neighborhood, got {hop1_iris:?}"
    );
    assert!(
        !hop1_iris.contains(&"urn:grafr:entity:src/repo_db.rs#insert_invoice"),
        "2-hop insert_invoice must not appear in 1-hop neighborhood"
    );

    assert!(
        !hop1["contract_links"].as_array().unwrap().is_empty(),
        "expected cross-language ContractLink in 1-hop neighborhood"
    );
    assert!(
        hop1["active_change_operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| op["kind"] == "intent_spec"),
        "expected active IntentSpec affecting bill_customer in neighborhood"
    );
    assert!(
        hop1["shacl_violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["focus_node"] == "urn:grafr:entity:src/api.rs#invoice_endpoint"),
        "expected SHACL PublicEndpointCuratedConceptShape violation on invoice_endpoint, got {:?}",
        hop1["shacl_violations"]
    );

    let ep_summary = hop1_entities
        .iter()
        .find(|e| e["entity_iri"] == "urn:grafr:entity:src/api.rs#invoice_endpoint")
        .unwrap();
    let ep_badges: Vec<&str> = ep_summary["badges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(ep_badges.contains(&"gate_failed"));

    let bill_summary = hop1_entities
        .iter()
        .find(|e| e["entity_iri"] == "urn:grafr:entity:src/service.rs#bill_customer")
        .unwrap();
    let bill_badges: Vec<&str> = bill_summary["badges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for b in ["inferred", "pending_change", "drifted"] {
        assert!(
            bill_badges.contains(&b),
            "expected '{b}' badge on bill_customer, got {bill_badges:?}"
        );
    }

    // 2-hop neighborhood around `invoice_endpoint` (`?hops=2`): now reaches `insert_invoice` as well!
    let hop2: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/neighborhood?iri={}&hops=2",
            "urn:grafr:entity:src/api.rs%23invoice_endpoint"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hop2["hops"], 2);
    let hop2_iris: Vec<&str> = hop2["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["entity_iri"].as_str())
        .collect();
    assert!(
        hop2_iris.contains(&"urn:grafr:entity:src/repo_db.rs#insert_invoice"),
        "expected 2-hop insert_invoice in 2-hop neighborhood, got {hop2_iris:?}"
    );
}

fn assert_zero_blank_nodes_turtle(label: &str, raw: &str) -> Vec<oxrdf::Triple> {
    assert!(
        !raw.contains("_:") && !raw.contains('['),
        "{label} must contain zero blank-node syntax:\n{raw}"
    );
    oxttl::TurtleParser::new()
        .for_slice(raw.as_bytes())
        .map(|item| {
            let t = item.unwrap_or_else(|e| panic!("{label} Turtle parse error: {e}"));
            assert!(!matches!(t.subject, oxrdf::NamedOrBlankNode::BlankNode(_)));
            assert!(!matches!(t.object, oxrdf::Term::BlankNode(_)));
            t
        })
        .collect()
}

fn assert_zero_blank_nodes_trig(label: &str, raw: &str) -> Vec<oxrdf::Quad> {
    assert!(
        !raw.contains("_:") && !raw.contains('['),
        "{label} must contain zero blank-node syntax:\n{raw}"
    );
    oxttl::TriGParser::new()
        .for_slice(raw.as_bytes())
        .map(|item| {
            let q = item.unwrap_or_else(|e| panic!("{label} TriG parse error: {e}"));
            assert!(!matches!(q.subject, oxrdf::NamedOrBlankNode::BlankNode(_)));
            assert!(!matches!(q.object, oxrdf::Term::BlankNode(_)));
            assert!(!matches!(q.graph_name, oxrdf::GraphName::BlankNode(_)));
            q
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutation_and_verification_endpoints_write_through_zero_blank_node_rdf_and_cache_gate_badges()
 {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use grafr_core::daemon::protocol::DaemonMetadata;
    use grafr_core::daemon::server::{DaemonServerOptions, run_worktree_daemon_with_options};
    use grafr_core::scaffold::scaffold_worktree;
    use grafr_mcp::make_mcp_stdio_handler;
    use grafr_semantic::SemanticIndexer;
    use grafr_server::{ServerAdapters, make_http_router_factory_with_adapters};
    use grafr_test_support::{FakeLlmProvider, InMemorySecretStore};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"mutate-verify-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\npub mod legacy;\n");
    repo.write_file(
        "src/legacy.rs",
        "pub fn legacy_pay(cents: u64) -> bool {\n    cents > 0\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use crate::legacy::legacy_pay;\n\n#[axum::post(\"/api/pay\")]\npub async fn pay_endpoint(cents: u64) -> bool {\n    legacy_pay(cents)\n}\n",
    );

    scaffold_worktree(repo.path()).expect("scaffold worktree");
    repo.git_commit_all("chore: scaffold grafr");

    let fake_llm = FakeLlmProvider::default().with_tokens_per_entity(110, 45);
    let adapters = ServerAdapters {
        llm_provider: Some(Arc::new(fake_llm.clone())),
        secret_store: Arc::new(InMemorySecretStore::new()),
    };
    let wt_path = repo.path().to_path_buf();
    let daemon_task = tokio::spawn(async move {
        let _ = run_worktree_daemon_with_options(
            &wt_path,
            DaemonServerOptions {
                indexer: Arc::new(SemanticIndexer::new()),
                http_router_factory: Some(make_http_router_factory_with_adapters(adapters)),
                mcp_stdio_handler: Some(make_mcp_stdio_handler()),
            },
        )
        .await;
    });

    // Wait for `.grafr/daemon.json` readiness.
    let meta_path = repo.grafr_dir().join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    let meta: DaemonMetadata = loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(parsed) = serde_json::from_str::<DaemonMetadata>(&raw)
        {
            break parsed;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for in-process daemon.json"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    let base = format!("http://127.0.0.1:{}", meta.port);
    let client = reqwest::Client::new();
    let cookie = format!("grafr_session={}", meta.token);

    let ontology_before = repo.read_file(".grafr/ontology.ttl");

    // 1. Dry-run semantic enrichment (`dry_run: true`) performs zero disk writes.
    let dry_res = client
        .post(format!("{base}/api/v1/semantic/enrich"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({ "dry_run": true }))
        .send()
        .await
        .expect("POST /api/v1/semantic/enrich dry_run");
    assert_eq!(dry_res.status(), reqwest::StatusCode::OK);
    let dry_json: serde_json::Value = dry_res.json().await.unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert!(dry_json["usage"]["total_tokens"].as_u64().unwrap_or(0) > 0);
    assert_eq!(fake_llm.recorded_requests().len(), 0);
    assert!(
        assert_zero_blank_nodes_turtle(
            "vocab after dry-run",
            &repo.read_file(".grafr/vocabulary.ttl")
        )
        .is_empty()
    );

    // 2. Live semantic enrichment (`dry_run: false`) writes Inferred concepts + bindings with prov:* metadata.
    let live_res = client
        .post(format!("{base}/api/v1/semantic/enrich"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({ "dry_run": false }))
        .send()
        .await
        .expect("POST /api/v1/semantic/enrich live");
    assert_eq!(live_res.status(), reqwest::StatusCode::OK);
    let live_json: serde_json::Value = live_res.json().await.unwrap();
    assert_eq!(live_json["dry_run"], false);
    assert!(live_json["proposed_concepts_written"].as_u64().unwrap_or(0) >= 2);
    assert!(live_json["proposed_bindings_written"].as_u64().unwrap_or(0) >= 2);
    assert_eq!(repo.read_file(".grafr/ontology.ttl"), ontology_before);

    let vocab_raw = repo.read_file(".grafr/vocabulary.ttl");
    assert_zero_blank_nodes_turtle("vocabulary.ttl after enrich", &vocab_raw);
    assert!(vocab_raw.contains("prov:wasAttributedTo"));
    assert_zero_blank_nodes_trig(
        "semantic/src.trig after enrich",
        &repo.read_file(".grafr/semantic/src.trig"),
    );

    // 3. Curation (`POST /api/v1/semantic/curate`): promote `pay_endpoint`, protect curated from reject, reject inferred `legacy_pay`, and merge duplicate concepts!
    let promote_res = client
        .post(format!("{base}/api/v1/semantic/curate"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({
            "action": "promote",
            "targets": ["urn:grafr:entity:src/api.rs#pay_endpoint"]
        }))
        .send()
        .await
        .expect("POST curate promote");
    assert_eq!(promote_res.status(), reqwest::StatusCode::OK);
    let promote_json: serde_json::Value = promote_res.json().await.unwrap();
    assert_eq!(
        promote_json["promoted_bindings"].as_array().unwrap().len(),
        1
    );

    // Rejecting a curated entity/concept without `force: true` must be blocked (`409` or `400`).
    let blocked_reject = client
        .post(format!("{base}/api/v1/semantic/curate"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({
            "action": "reject",
            "targets": ["urn:grafr:entity:src/api.rs#pay_endpoint"]
        }))
        .send()
        .await
        .expect("POST curate reject on curated");
    assert!(
        matches!(
            blocked_reject.status(),
            reqwest::StatusCode::CONFLICT | reqwest::StatusCode::BAD_REQUEST
        ),
        "expected 409/400 rejecting curated binding without force, got {}",
        blocked_reject.status()
    );

    // Rejecting an inferred binding (`legacy_pay`) succeeds.
    let ok_reject = client
        .post(format!("{base}/api/v1/semantic/curate"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({
            "action": "reject",
            "targets": ["urn:grafr:entity:src/legacy.rs#legacy_pay"]
        }))
        .send()
        .await
        .expect("POST curate reject on inferred");
    assert_eq!(ok_reject.status(), reqwest::StatusCode::OK);

    // Merge duplicate concept `legacy` into `api`!
    let merge_res = client
        .post(format!("{base}/api/v1/semantic/curate"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({
            "action": "merge",
            "source_concept_iri": "urn:grafr:concept:legacy",
            "target_concept_iri": "urn:grafr:concept:api"
        }))
        .send()
        .await
        .expect("POST curate merge");
    assert_eq!(merge_res.status(), reqwest::StatusCode::OK);
    let merge_json: serde_json::Value = merge_res.json().await.unwrap();
    assert_eq!(merge_json["target_concept"], "urn:grafr:concept:api");
    assert_zero_blank_nodes_turtle(
        "vocabulary.ttl after merge",
        &repo.read_file(".grafr/vocabulary.ttl"),
    );

    // 4. One-click SHACL shape templates (`POST /api/v1/shapes/template` & `GET /api/v1/shapes`).
    for tpl_body in [
        serde_json::json!({ "template": "no-circular-modules" }),
        serde_json::json!({
            "template": "forbid-dependency",
            "from": "src/api.rs",
            "to": "src/legacy.rs"
        }),
        serde_json::json!({ "template": "require-endpoint-concept" }),
    ] {
        let tpl_res = client
            .post(format!("{base}/api/v1/shapes/template"))
            .header(reqwest::header::COOKIE, &cookie)
            .json(&tpl_body)
            .send()
            .await
            .expect("POST /api/v1/shapes/template");
        assert_eq!(tpl_res.status(), reqwest::StatusCode::OK);
    }
    assert_zero_blank_nodes_turtle(
        "architecture.shacl.ttl after templates",
        &repo.read_file(".grafr/shapes/architecture.shacl.ttl"),
    );

    let shapes_list: serde_json::Value = client
        .get(format!("{base}/api/v1/shapes"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        shapes_list["builtin_templates"].as_array().unwrap().len(),
        3
    );

    // 5. Plan mutations (`POST /api/v1/plan/mutate` & `GET /api/v1/plan`).
    let add_ent_res: serde_json::Value = client
        .post(format!("{base}/api/v1/plan/mutate"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({
            "action": "require_entity",
            "entity_kind": "Callable",
            "bound_concept": "api",
            "intent_prompt": "Introduce modern payment processor"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let req_ent_iri = add_ent_res["outcome"]["operation_iri"]
        .as_str()
        .expect("operation_iri")
        .to_string();

    for mutation in [
        serde_json::json!({
            "action": "require_relation",
            "source": "urn:grafr:entity:src/api.rs#pay_endpoint",
            "target": req_ent_iri,
            "relation_kind": "calls"
        }),
        serde_json::json!({
            "action": "forbid_relation",
            "source": "src/api.rs",
            "target": "src/legacy.rs",
            "relation_kind": "calls"
        }),
        serde_json::json!({
            "action": "intent_spec",
            "target_entity": req_ent_iri,
            "intent_prompt": "Reject zero-cent payments deterministically."
        }),
    ] {
        let m_res = client
            .post(format!("{base}/api/v1/plan/mutate"))
            .header(reqwest::header::COOKIE, &cookie)
            .json(&mutation)
            .send()
            .await
            .expect("POST /api/v1/plan/mutate");
        assert_eq!(m_res.status(), reqwest::StatusCode::OK);
    }

    assert_zero_blank_nodes_trig(
        "desired.trig after plan mutations",
        &repo.read_file(".grafr/desired.trig"),
    );

    let plan_get: serde_json::Value = client
        .get(format!("{base}/api/v1/plan"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plan_get["total_operations"], 4);
    assert_eq!(plan_get["unsatisfied_count"], 4);

    // 6. `POST /api/v1/verify/run`:
    // First, uncommitted Governance edits (`shapes/` & `desired.trig`) fail Stage 1 when `allow_governance_edits` is false!
    let gov_fail: serde_json::Value = client
        .post(format!("{base}/api/v1/verify/run"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gov_fail["passed"], false);
    assert_eq!(gov_fail["governance"]["passed"], false);

    // Commit human-approved Governance baseline; now Stage 1 passes, while Stage 2 Semantic Gate fails (`src/api.rs` still calls `src/legacy.rs`).
    repo.git_commit_all("chore: commit governance rules and active change plan");

    let sem_fail: serde_json::Value = client
        .post(format!("{base}/api/v1/verify/run"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sem_fail["passed"], false);
    assert_eq!(sem_fail["governance"]["passed"], true);
    assert_eq!(sem_fail["semantic_gate"]["passed"], false);

    // Confirm `/api/v1/graph/hierarchy` reflects `"gate_failed"` badge on `src/api.rs` while failing.
    let l2_failing: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=2"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let api_mod_failing = l2_failing["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "urn:grafr:entity:src/api.rs")
        .expect("src/api.rs module in L2");
    assert!(
        api_mod_failing["badges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "gate_failed")
    );

    // Reconcile code, bind `gr:realizedBy` via `POST /api/v1/plan/mutate`, and re-run `POST /api/v1/verify/run` -> GREEN!
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod legacy;\npub mod processor;\n",
    );
    repo.write_file(
        "src/processor.rs",
        "pub fn execute_payment(cents: u64) -> bool {\n    cents > 0\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use crate::processor::execute_payment;\n\n#[axum::post(\"/api/pay\")]\npub async fn pay_endpoint(cents: u64) -> bool {\n    execute_payment(cents)\n}\n",
    );

    let bind_res = client
        .post(format!("{base}/api/v1/plan/mutate"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({
            "action": "bind",
            "operation_iri": req_ent_iri,
            "realized_entity_iri": "urn:grafr:entity:src/processor.rs#execute_payment"
        }))
        .send()
        .await
        .expect("POST plan/mutate bind");
    assert_eq!(bind_res.status(), reqwest::StatusCode::OK);

    let verify_green: serde_json::Value = client
        .post(format!("{base}/api/v1/verify/run"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        verify_green["passed"], true,
        "expected green verification report, got {verify_green:#}"
    );

    // Confirm `"gate_failed"` badge is now cleared on `src/api.rs`!
    let l2_green: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=2"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let api_mod_green = l2_green["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "urn:grafr:entity:src/api.rs")
        .expect("src/api.rs module in L2 after green verify");
    assert!(
        !api_mod_green["badges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "gate_failed"),
        "gate_failed badge must clear once verification passes, got {:?}",
        api_mod_green["badges"]
    );

    // Complete plan via `POST /api/v1/plan/mutate` -> `.grafr/desired.trig` returns to 0 quads at rest!
    let complete_res = client
        .post(format!("{base}/api/v1/plan/mutate"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({ "action": "complete" }))
        .send()
        .await
        .expect("POST plan/mutate complete");
    assert_eq!(complete_res.status(), reqwest::StatusCode::OK);
    assert!(
        assert_zero_blank_nodes_trig(
            "desired.trig at rest",
            &repo.read_file(".grafr/desired.trig")
        )
        .is_empty()
    );

    // Shut down in-process daemon task cleanly without blocking the Tokio runtime worker.
    let stop_root = repo.path().to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        grafr_core::daemon::client::DaemonClient::for_worktree(&stop_root).stop_no_spawn()
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(3), daemon_task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sparql_workbench_endpoint_returns_matched_iris_and_guards_updates_against_unconfirmed_protected_and_blank_nodes()
 {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"sparql-workbench\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/lib.rs",
        "pub fn validate_cart(items: usize) -> bool {\n    items > 0\n}\n",
    );

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token");
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();

    // 1. Reject unconfirmed SPARQL Update (`confirm_update: false`).
    let unconfirmed = client
        .post(format!("{base}/api/v1/sparql"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "query": "PREFIX skos: <http://www.w3.org/2004/02/skos/core#> INSERT DATA { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:cart> a skos:Concept . } }",
            "confirm_update": false
        }))
        .send()
        .await
        .expect("POST unconfirmed SPARQL update");
    assert!(
        matches!(
            unconfirmed.status(),
            reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::FORBIDDEN
        ),
        "unconfirmed SPARQL Update must be rejected with 400/403, got {}",
        unconfirmed.status()
    );
    assert!(
        assert_zero_blank_nodes_turtle(
            "vocabulary.ttl unchanged",
            &repo.read_file(".grafr/vocabulary.ttl")
        )
        .is_empty()
    );

    // 2. Reject confirmed mutations targeting `urn:grafr:graph:actual`, `urn:grafr:graph:ontology`, or introducing blank nodes (`_:`).
    for forbidden_update in [
        "PREFIX gr: <https://grafr.dev/ontology/core#> INSERT DATA { GRAPH <urn:grafr:graph:actual> { <urn:grafr:entity:fake.rs> a gr:Module . } }",
        "CLEAR SILENT GRAPH <urn:grafr:graph:actual>",
        "PREFIX owl: <http://www.w3.org/2002/07/owl#> INSERT DATA { GRAPH <urn:grafr:graph:ontology> { <https://grafr.dev/ontology/core#Rogue> a owl:Class . } }",
        "PREFIX skos: <http://www.w3.org/2004/02/skos/core#> INSERT DATA { GRAPH <urn:grafr:graph:vocabulary> { _:anon a skos:Concept . } }",
        "PREFIX skos: <http://www.w3.org/2004/02/skos/core#> INSERT DATA { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:x> skos:related [ a skos:Concept ] . } }",
    ] {
        let bad_res = client
            .post(format!("{base}/api/v1/sparql"))
            .bearer_auth(token)
            .json(&serde_json::json!({
                "query": forbidden_update,
                "confirm_update": true
            }))
            .send()
            .await
            .expect("POST forbidden SPARQL update");
        assert!(
            matches!(
                bad_res.status(),
                reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::FORBIDDEN
            ),
            "forbidden update '{forbidden_update}' must return 400/403, got {}",
            bad_res.status()
        );
    }

    // 3. Confirmed update against `vocabulary` and `semantic` writes through zero-blank-node files on disk.
    let valid_update = r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:cart> a skos:Concept ;
                    skos:prefLabel "Shopping Cart" ;
                    gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:cart_b1> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/lib.rs#validate_cart> ;
                    gr:boundConcept <urn:grafr:concept:cart> ;
                    gr:interfaceFingerprint "blake3:cart" ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" .
            }
        }
    "#;
    let upd_res = client
        .post(format!("{base}/api/v1/sparql"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "query": valid_update,
            "confirm_update": true
        }))
        .send()
        .await
        .expect("POST valid confirmed SPARQL update");
    assert_eq!(upd_res.status(), reqwest::StatusCode::OK);
    assert_eq!(
        assert_zero_blank_nodes_turtle(
            "vocabulary.ttl after sparql",
            &repo.read_file(".grafr/vocabulary.ttl")
        )
        .len(),
        3
    );
    assert_eq!(
        assert_zero_blank_nodes_trig(
            "semantic/src.trig after sparql",
            &repo.read_file(".grafr/semantic/src.trig")
        )
        .len(),
        6
    );

    // 4. Read-only SELECT across Named Graphs returns bindings AND `matched_iris` for UI canvas highlighting!
    let read_res = client
        .post(format!("{base}/api/v1/sparql"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "query": r#"
                PREFIX gr: <https://grafr.dev/ontology/core#>
                SELECT ?entity ?concept WHERE {
                    GRAPH <urn:grafr:graph:actual> { ?entity a gr:Callable . }
                    GRAPH <urn:grafr:graph:semantic> {
                        ?b gr:subjectEntity ?entity ;
                           gr:boundConcept ?concept .
                    }
                }
            "#
        }))
        .send()
        .await
        .expect("POST read-only SPARQL SELECT");
    assert_eq!(read_res.status(), reqwest::StatusCode::OK);
    let read_json: serde_json::Value = read_res.json().await.unwrap();
    let matched: Vec<&str> = read_json["matched_iris"]
        .as_array()
        .expect("matched_iris array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(matched.contains(&"urn:grafr:entity:src/lib.rs#validate_cart"));
    assert!(matched.contains(&"urn:grafr:concept:cart"));
    assert!(
        !matched
            .iter()
            .any(|iri| iri.starts_with("urn:grafr:graph:")),
        "Named Graph container IRIs should not pollute canvas matched_iris: {matched:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_events_stream_realtime_watcher_relocation_drift_plan_and_verify_events_and_hold_daemon_alive()
 {
    use std::time::{Duration, Instant};

    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::{
        Error as WsError, Message as WsMessage, client::IntoClientRequest,
    };

    let ws = TestWorkspace::new().expect("create test workspace");
    // Set a short 450ms inactivity timeout so we verify the open WebSocket session guard holds
    // the background daemon alive past idle expiration and lets it exit once closed!
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_DAEMON_IDLE_TIMEOUT_MS", "450");

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"ws-live-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod billing;\n");
    repo.write_file(
        "src/billing/mod.rs",
        "pub fn charge_invoice(amount_cents: u64) -> bool {\n    amount_cents > 0\n}\n",
    );

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let pid = serve_json["pid"].as_u64().expect("pid") as u32;
    let ws_url = serve_json["ws_url"].as_str().expect("ws_url").to_string();
    let base = format!("http://127.0.0.1:{port}");

    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token").to_string();

    // 1. Verify WebSocket upgrade enforces 401 without auth and 403 on evil / null Origin!
    let unauth_req = ws_url.clone().into_client_request().unwrap();
    match tokio_tungstenite::connect_async(unauth_req).await {
        Err(WsError::Http(resp)) => assert_eq!(resp.status().as_u16(), 401),
        other => panic!("expected 401 on unauthenticated WS handshake, got {other:?}"),
    }

    for bad_origin in ["https://evil.example", "null"] {
        let mut bad_req = ws_url.clone().into_client_request().unwrap();
        bad_req
            .headers_mut()
            .insert("Origin", bad_origin.parse().unwrap());
        bad_req
            .headers_mut()
            .insert("Cookie", format!("grafr_session={token}").parse().unwrap());
        match tokio_tungstenite::connect_async(bad_req).await {
            Err(WsError::Http(resp)) => assert_eq!(
                resp.status().as_u16(),
                403,
                "WS upgrade with Origin '{bad_origin}' must return 403 Forbidden"
            ),
            other => panic!("expected 403 on WS Origin '{bad_origin}', got {other:?}"),
        }
    }

    // 2. Bootstrap browser session cookie via `POST /api/v1/auth/session` and connect WebSocket
    // using ONLY the `HttpOnly` cookie and loopback `Origin` (zero `Authorization: Bearer` header!).
    let client = reqwest::Client::new();
    let auth_res = client
        .post(format!("{base}/api/v1/auth/session"))
        .header("Origin", &base)
        .json(&serde_json::json!({ "token": token }))
        .send()
        .await
        .expect("bootstrap session cookie");
    assert_eq!(auth_res.status(), reqwest::StatusCode::OK);
    let raw_set_cookie = auth_res
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie");
    let cookie_kv = raw_set_cookie
        .split(';')
        .next()
        .expect("cookie key=val")
        .to_string();

    let mut ws_req = ws_url.into_client_request().unwrap();
    ws_req.headers_mut().insert("Origin", base.parse().unwrap());
    ws_req
        .headers_mut()
        .insert("Cookie", cookie_kv.parse().unwrap());

    let (mut ws_stream, upgrade_resp) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("connect authenticated WS /api/v1/events");
    assert_eq!(upgrade_resp.status().as_u16(), 101);

    // 3. Verify connected WebSocket holds `ActivityTracker` session guard alive past 450ms idle timeout!
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert!(
        grafr_test_support::is_grafr_process_alive(pid),
        "daemon must stay alive while a WebSocket client is connected"
    );

    let mut recv_until_event = async |expected_event: &str| -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(rem, ws_stream.next()).await {
                Ok(Some(Ok(WsMessage::Text(txt)))) => {
                    let val: serde_json::Value =
                        serde_json::from_str(&txt).expect("parse WS event JSON");
                    if val["event"].as_str() == Some(expected_event) {
                        return val;
                    }
                }
                Ok(Some(Ok(_))) => continue,
                other => panic!(
                    "WebSocket closed or errored while waiting for '{expected_event}': {other:?}"
                ),
            }
        }
        panic!("timed out waiting for WebSocket event '{expected_event}'");
    };

    // Fetch current `charge_invoice` fingerprint and seed a Curated SemanticBinding via `/api/v1/sparql`.
    let fp_res: serde_json::Value = client
        .post(format!("{base}/api/v1/sparql"))
        .header(reqwest::header::COOKIE, &cookie_kv)
        .json(&serde_json::json!({
            "query": "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?fp WHERE { GRAPH <urn:grafr:graph:actual> { <urn:grafr:entity:src/billing/mod.rs#charge_invoice> gr:interfaceFingerprint ?fp } }"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let initial_fp = fp_res["results"]["bindings"][0]["fp"]["value"]
        .as_str()
        .expect("charge_invoice fingerprint");

    let seed_sparql = format!(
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
                <urn:grafr:binding:b_charge_invoice> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/billing/mod.rs#charge_invoice> ;
                    gr:boundConcept <urn:grafr:concept:billing> ;
                    gr:interfaceFingerprint "{initial_fp}" ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" .
            }}
        }}
        "#
    );
    client
        .post(format!("{base}/api/v1/sparql"))
        .header("Origin", &base)
        .header(reqwest::header::COOKIE, &cookie_kv)
        .json(&serde_json::json!({
            "query": seed_sparql,
            "confirm_update": true
        }))
        .send()
        .await
        .unwrap();
    let graph_ev = recv_until_event("graph_updated").await;
    assert!(graph_ev["sequence"].as_u64().unwrap_or(0) >= 1);

    // 4. Live filesystem watcher event 1: internal function-body edit -> `index_updated`!
    repo.write_file(
        "src/billing/mod.rs",
        "pub fn charge_invoice(amount_cents: u64) -> bool {\n    let min_cents = 1;\n    amount_cents >= min_cents\n}\n",
    );
    let idx_ev = recv_until_event("index_updated").await;
    assert!(idx_ev["payload"]["files_indexed"].as_u64().unwrap_or(0) >= 2);

    // 5. Live filesystem watcher event 2: file move (`src/billing/mod.rs` -> `src/payments/gateway.rs`) -> `bindings_relocated`!
    std::fs::remove_dir_all(repo.path().join("src/billing")).expect("remove old src/billing dir");
    repo.write_file("src/lib.rs", "pub mod payments;\n");
    repo.write_file("src/payments/mod.rs", "pub mod gateway;\n");
    repo.write_file(
        "src/payments/gateway.rs",
        "pub fn charge_invoice(amount_cents: u64) -> bool {\n    let min_cents = 1;\n    amount_cents >= min_cents\n}\n",
    );
    let reloc_ev = recv_until_event("bindings_relocated").await;
    assert_eq!(
        reloc_ev["payload"]["relocated_entities"]["urn:grafr:entity:src/billing/mod.rs#charge_invoice"],
        "urn:grafr:entity:src/payments/gateway.rs#charge_invoice"
    );

    // 6. Live filesystem watcher event 3: public signature change -> `drift_detected`!
    repo.write_file(
        "src/payments/gateway.rs",
        "pub fn charge_invoice(amount_cents: u64, currency: &str) -> bool {\n    !currency.is_empty() && amount_cents >= 1\n}\n",
    );
    let drift_ev = recv_until_event("drift_detected").await;
    assert!(
        !drift_ev["payload"]["newly_drifted_bindings"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 7. REST mutation & verification events: `semantic_updated`, `shapes_updated`, `plan_updated`, `verification_completed`!
    client
        .post(format!("{base}/api/v1/semantic/curate"))
        .header("Origin", &base)
        .header(reqwest::header::COOKIE, &cookie_kv)
        .json(&serde_json::json!({
            "action": "promote",
            "targets": ["urn:grafr:entity:src/payments/gateway.rs#charge_invoice"]
        }))
        .send()
        .await
        .unwrap();
    let _ = recv_until_event("semantic_updated").await;

    client
        .post(format!("{base}/api/v1/shapes/template"))
        .header("Origin", &base)
        .header(reqwest::header::COOKIE, &cookie_kv)
        .json(&serde_json::json!({ "template": "no-circular-modules" }))
        .send()
        .await
        .unwrap();
    let _ = recv_until_event("shapes_updated").await;

    client
        .post(format!("{base}/api/v1/plan/mutate"))
        .header("Origin", &base)
        .header(reqwest::header::COOKIE, &cookie_kv)
        .json(&serde_json::json!({
            "action": "require_entity",
            "entity_kind": "Callable",
            "repo_path": "src/payments/refund.rs",
            "qualified_name": "refund_invoice"
        }))
        .send()
        .await
        .unwrap();
    let plan_ev = recv_until_event("plan_updated").await;
    assert_eq!(plan_ev["payload"]["total_operations"], 1);

    client
        .post(format!("{base}/api/v1/verify/run"))
        .header("Origin", &base)
        .header(reqwest::header::COOKIE, &cookie_kv)
        .json(&serde_json::json!({ "allow_governance_edits": true }))
        .send()
        .await
        .unwrap();
    let verify_ev = recv_until_event("verification_completed").await;
    assert_eq!(verify_ev["payload"]["passed"], false);
    assert_eq!(verify_ev["payload"]["unsatisfied_plan_count"], 1);

    // 8. Close WebSocket connection -> daemon must now shut down automatically after 450ms inactivity!
    let _ = ws_stream.close(None).await;
    drop(ws_stream);

    let shutdown_deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < shutdown_deadline && grafr_test_support::is_grafr_process_alive(pid) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !grafr_test_support::is_grafr_process_alive(pid),
        "daemon should shut down after last WebSocket client disconnects and idle timeout elapses"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hierarchy_renders_planned_modules_planned_require_edges_and_behavioral_gate_failures() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"planned-graph-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\n");
    repo.write_file(
        "src/api.rs",
        "pub fn handle_order(amount: u64) -> bool {\n    amount > 0\n}\n",
    );

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token").to_string();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();

    // 1. Add RequireEntity for a NEW module (`src/payments/gateway.rs`) that does not exist yet on disk.
    let add_ent: serde_json::Value = client
        .post(format!("{base}/api/v1/plan/mutate"))
        .bearer_auth(&token)
        .json(&serde_json::json!({
            "action": "require_entity",
            "entity_kind": "Callable",
            "repo_path": "src/payments/gateway.rs",
            "qualified_name": "charge",
            "intent_prompt": "Charge payment gateway"
        }))
        .send()
        .await
        .expect("require_entity")
        .json()
        .await
        .unwrap();
    let req_ent_iri = add_ent["outcome"]["operation_iri"]
        .as_str()
        .expect("operation_iri")
        .to_string();

    // 2. Add RequireRelation from `src/api.rs#handle_order` -> unrealized RequireEntity `charge`.
    let add_rel = client
        .post(format!("{base}/api/v1/plan/mutate"))
        .bearer_auth(&token)
        .json(&serde_json::json!({
            "action": "require_relation",
            "source": "urn:grafr:entity:src/api.rs#handle_order",
            "target": req_ent_iri,
            "relation_kind": "calls"
        }))
        .send()
        .await
        .expect("require_relation");
    assert_eq!(add_rel.status(), reqwest::StatusCode::OK);

    // 3. Level 2 shows `planned_module` for `src/payments/gateway.rs` AND `planned_require` (`planned`) edge!
    let l2: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=2"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let planned_mod = l2["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "urn:grafr:entity:src/payments/gateway.rs")
        .expect("expected planned_module node in L2");
    assert_eq!(planned_mod["kind"], "planned_module");
    assert_eq!(
        planned_mod["drilldown_parent"],
        "urn:grafr:entity:src/payments/gateway.rs"
    );
    assert!(
        l2["edges"].as_array().unwrap().iter().any(|e| {
            e["kind"] == "planned_require"
                && e["confidence"] == "planned"
                && e["source"] == "urn:grafr:entity:src/api.rs"
                && e["target"] == "urn:grafr:entity:src/payments/gateway.rs"
        }),
        "expected planned_require edge in L2, got {:?}",
        l2["edges"]
    );

    // 4. Drilling into the planned module at Level 3 renders `planned_entity` + 1-hop `planned_require` edge!
    let l3_planned: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=3&parent=urn:grafr:entity:src/payments/gateway.rs"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        l3_planned["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == req_ent_iri
                && n["kind"] == "planned_entity"
                && n["label"] == "charge"),
        "expected planned_entity node in L3 drilldown, got {:?}",
        l3_planned["nodes"]
    );
    assert!(
        l3_planned["edges"].as_array().unwrap().iter().any(|e| {
            e["kind"] == "planned_require"
                && e["confidence"] == "planned"
                && e["source"] == "urn:grafr:entity:src/api.rs#handle_order"
                && e["target"] == req_ent_iri
        }),
        "expected planned_require edge in L3, got {:?}",
        l3_planned["edges"]
    );

    // 5. Behavioral Gate failure surfaces `behavioral_failed: true` and `gate_failed` badge on canvas nodes!
    // Clear the active plan first so only Behavioral Gate fails (with root-level nodes showing `gate_failed`).
    let clear_plan = client
        .post(format!("{base}/api/v1/plan/mutate"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "action": "complete", "force": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(clear_plan.status(), reqwest::StatusCode::OK);

    let cfg_raw = repo.read_file(".grafr/config.toml");
    let updated_cfg = cfg_raw.replace("test = []", "test = [\"false\"]");
    assert_ne!(
        updated_cfg, cfg_raw,
        "expected `test = []` in .grafr/config.toml:\n{cfg_raw}"
    );
    repo.write_file(".grafr/config.toml", updated_cfg);
    repo.git_commit_all("chore: add failing behavioral verification command");
    repo.run_grafr(&["trust", "--yes"]).assert_success();

    let verify_res: serde_json::Value = client
        .post(format!("{base}/api/v1/verify/run"))
        .bearer_auth(&token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(verify_res["semantic_gate"]["passed"], true);
    assert_eq!(verify_res["behavioral_gate"]["passed"], false);

    let l1_beh_fail: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(l1_beh_fail["behavioral_failed"], true);
    assert!(
        l1_beh_fail["nodes"].as_array().unwrap().iter().any(|n| {
            n["badges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b == "gate_failed")
        }),
        "expected gate_failed badge on Level 1 root nodes on Behavioral Gate failure, got {:?}",
        l1_beh_fail["nodes"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hierarchy_shacl_cache_reuses_violations_across_requests_and_invalidates_on_change() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use grafr_core::daemon::protocol::DaemonMetadata;
    use grafr_core::daemon::server::{DaemonServerOptions, run_worktree_daemon_with_options};
    use grafr_core::scaffold::scaffold_worktree;
    use grafr_mcp::make_mcp_stdio_handler;
    use grafr_semantic::SemanticIndexer;
    use grafr_server::{
        ServerAdapters, graph::shacl_cache_stats_for_worktree,
        make_http_router_factory_with_adapters,
    };
    use grafr_test_support::InMemorySecretStore;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"shacl-cache-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\n");
    repo.write_file(
        "src/api.rs",
        "#[axum::post(\"/api/ping\")]\npub async fn ping_ep() -> bool {\n    true\n}\n",
    );

    scaffold_worktree(repo.path()).expect("scaffold");
    repo.git_commit_all("chore: scaffold");

    let adapters = ServerAdapters {
        llm_provider: None,
        secret_store: Arc::new(InMemorySecretStore::new()),
    };
    let wt_path = repo.path().to_path_buf();
    let daemon_task = tokio::spawn(async move {
        let _ = run_worktree_daemon_with_options(
            &wt_path,
            DaemonServerOptions {
                indexer: Arc::new(SemanticIndexer::new()),
                http_router_factory: Some(make_http_router_factory_with_adapters(adapters)),
                mcp_stdio_handler: Some(make_mcp_stdio_handler()),
            },
        )
        .await;
    });

    let meta_path = repo.grafr_dir().join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    let meta: DaemonMetadata = loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(parsed) = serde_json::from_str::<DaemonMetadata>(&raw)
        {
            break parsed;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for daemon.json"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    let base = format!("http://127.0.0.1:{}", meta.port);
    let client = reqwest::Client::new();

    // Install a SHACL shape that produces a violation on `ping_ep`.
    let tpl_res = client
        .post(format!("{base}/api/v1/shapes/template"))
        .bearer_auth(&meta.token)
        .json(&serde_json::json!({ "template": "require-endpoint-concept" }))
        .send()
        .await
        .unwrap();
    assert_eq!(tpl_res.status(), reqwest::StatusCode::OK);

    let s0 = shacl_cache_stats_for_worktree(repo.path());

    // First hierarchy request misses cache and runs SHACL validation.
    let r1: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=domain"))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s1 = shacl_cache_stats_for_worktree(repo.path());
    assert_eq!(s1.misses, s0.misses + 1);
    let src_cluster = r1["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "urn:grafr:cluster:unmapped:src")
        .expect("expected unmapped:src cluster in r1");
    assert!(
        src_cluster["badges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "gate_failed"),
        "expected gate_failed badge on unmapped:src in r1: {r1:#}"
    );

    // Subsequent drill-down & lens switches reuse the cached SHACL violations!
    for query in [
        "level=2&lens=domain",
        "level=1&lens=role",
        "level=3&parent=urn:grafr:entity:src/api.rs",
    ] {
        let res = client
            .get(format!("{base}/api/v1/graph/hierarchy?{query}"))
            .bearer_auth(&meta.token)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK);
    }
    let s2 = shacl_cache_stats_for_worktree(repo.path());
    assert_eq!(
        s2.misses, s1.misses,
        "repeated hierarchy drill-downs/lens switches must hit SHACL cache without re-running SHACL validation"
    );
    assert_eq!(s2.hits, s1.hits + 3);

    // Modifying semantic graph invalidates the cache key automatically.
    let sparql_upd = client
        .post(format!("{base}/api/v1/sparql"))
        .bearer_auth(&meta.token)
        .json(&serde_json::json!({
            "query": r#"
                PREFIX gr: <https://grafr.dev/ontology/core#>
                PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
                INSERT DATA {
                    GRAPH <urn:grafr:graph:vocabulary> {
                        <urn:grafr:concept:health> a skos:Concept ;
                            skos:prefLabel "Health" ;
                            gr:curationState "curated" .
                    }
                    GRAPH <urn:grafr:graph:semantic> {
                        <urn:grafr:binding:b_ping> a gr:SemanticBinding ;
                            gr:subjectEntity <urn:grafr:entity:src/api.rs#ping_ep> ;
                            gr:boundConcept <urn:grafr:concept:health> ;
                            gr:interfaceFingerprint "blake3:ping" ;
                            gr:curationState "curated" ;
                            gr:driftState "verified" .
                    }
                }
            "#,
            "confirm_update": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sparql_upd.status(), reqwest::StatusCode::OK);

    let r_after: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=domain"))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s3 = shacl_cache_stats_for_worktree(repo.path());
    assert_eq!(
        s3.misses,
        s2.misses + 1,
        "semantic update must invalidate SHACL cache key"
    );
    assert!(
        !r_after["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["badges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b == "gate_failed")),
        "violation must clear after binding ping_ep to curated concept, got {r_after:#}"
    );

    let stop_root = repo.path().to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        grafr_core::daemon::client::DaemonClient::for_worktree(&stop_root).stop_no_spawn()
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(3), daemon_task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_lagged_receiver_emits_resync_required_event() {
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    use futures_util::StreamExt;
    use grafr_core::daemon::protocol::DaemonMetadata;
    use grafr_core::daemon::server::{
        DaemonHandle, DaemonServerOptions, HttpRouterFactory, run_worktree_daemon_with_options,
    };
    use grafr_core::scaffold::scaffold_worktree;
    use grafr_mcp::make_mcp_stdio_handler;
    use grafr_semantic::SemanticIndexer;
    use grafr_server::{ServerAdapters, build_server_router_with_adapters};
    use grafr_test_support::InMemorySecretStore;
    use tokio_tungstenite::tungstenite::{Message as WsMessage, client::IntoClientRequest};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"ws-lag-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn noop() {}\n");

    scaffold_worktree(repo.path()).expect("scaffold");
    repo.git_commit_all("chore: scaffold");

    let captured_handle: Arc<OnceLock<DaemonHandle>> = Arc::new(OnceLock::new());
    let handle_slot = Arc::clone(&captured_handle);
    let adapters = ServerAdapters {
        llm_provider: None,
        secret_store: Arc::new(InMemorySecretStore::new()),
    };
    let router_factory: HttpRouterFactory = Arc::new(move |handle| {
        let _ = handle_slot.set(handle.clone());
        build_server_router_with_adapters(handle, adapters.clone())
    });

    let wt_path = repo.path().to_path_buf();
    let daemon_task = tokio::spawn(async move {
        let _ = run_worktree_daemon_with_options(
            &wt_path,
            DaemonServerOptions {
                indexer: Arc::new(SemanticIndexer::new()),
                http_router_factory: Some(router_factory),
                mcp_stdio_handler: Some(make_mcp_stdio_handler()),
            },
        )
        .await;
    });

    let meta_path = repo.grafr_dir().join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    let meta: DaemonMetadata = loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(parsed) = serde_json::from_str::<DaemonMetadata>(&raw)
        {
            break parsed;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for daemon.json"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    let base = format!("http://127.0.0.1:{}", meta.port);
    let ws_url = format!("ws://127.0.0.1:{}/api/v1/events", meta.port);
    let mut ws_req = ws_url.into_client_request().unwrap();
    ws_req.headers_mut().insert("Origin", base.parse().unwrap());
    ws_req.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", meta.token).parse().unwrap(),
    );

    let (mut ws_stream, upgrade_resp) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("connect WS");
    assert_eq!(upgrade_resp.status().as_u16(), 101);

    // Confirm the server task has subscribed to `events_tx` via a probe event, then burst >256
    // events to reliably lag the receiver without relying on a fixed sleep.
    let handle = captured_handle.get().expect("captured DaemonHandle");
    let sub_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        handle.broadcast_event("probe_ready", serde_json::json!({}));
        match tokio::time::timeout(Duration::from_millis(25), ws_stream.next()).await {
            Ok(Some(Ok(WsMessage::Text(txt)))) => {
                let val: serde_json::Value = serde_json::from_str(&txt).unwrap();
                if val["event"] == "probe_ready" {
                    break;
                }
            }
            Ok(Some(Ok(_))) => continue,
            Err(_) if Instant::now() < sub_deadline => continue,
            other => panic!("WS did not subscribe in time before burst: {other:?}"),
        }
    }
    for idx in 0..300 {
        handle.broadcast_event("plan_updated", serde_json::json!({ "burst": idx }));
    }

    let recv_deadline = Instant::now() + Duration::from_secs(5);
    let resync_ev = loop {
        let rem = recv_deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(rem, ws_stream.next()).await {
            Ok(Some(Ok(WsMessage::Text(txt)))) => {
                let val: serde_json::Value = serde_json::from_str(&txt).unwrap();
                if val["event"] == "resync_required" {
                    break val;
                }
            }
            Ok(Some(Ok(_))) => continue,
            other => panic!("unexpected WS state waiting for resync_required: {other:?}"),
        }
    };

    assert_eq!(resync_ev["event"], "resync_required");
    assert_eq!(resync_ev["sequence"], 0);
    assert!(
        resync_ev["payload"]["skipped"].as_u64().unwrap_or(0) > 0,
        "expected positive skipped count in resync_required payload: {resync_ev}"
    );

    let _ = ws_stream.close(None).await;
    let stop_root = repo.path().to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        grafr_core::daemon::client::DaemonClient::for_worktree(&stop_root).stop_no_spawn()
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(3), daemon_task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sparql_endpoint_rejects_multi_statement_and_graph_transfer_mutations_on_protected_graphs()
{
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"sparql-guard-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn ok() {}\n");

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("serve port") as u16;
    let daemon_meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let token = daemon_meta["token"].as_str().expect("daemon token");
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();

    let forbidden_updates = [
        r#"DELETE DATA { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:x> <urn:grafr:p> "v" } }; CLEAR SILENT GRAPH <urn:grafr:graph:actual>"#,
        r#"MOVE GRAPH <urn:grafr:graph:semantic> TO GRAPH <urn:grafr:graph:actual>"#,
        r#"MOVE GRAPH <urn:grafr:graph:actual> TO GRAPH <urn:grafr:graph:semantic>"#,
        r#"COPY GRAPH <urn:grafr:graph:vocabulary> TO GRAPH <urn:grafr:graph:ontology>"#,
        r#"ADD GRAPH <urn:grafr:graph:semantic> TO GRAPH <urn:grafr:graph:actual>"#,
        r#"ADD GRAPH <urn:grafr:graph:desired> TO GRAPH <urn:grafr:graph:ontology>"#,
    ];

    for query in forbidden_updates {
        let res = client
            .post(format!("{base}/api/v1/sparql"))
            .bearer_auth(token)
            .json(&serde_json::json!({
                "query": query,
                "confirm_update": true,
            }))
            .send()
            .await
            .expect("POST /api/v1/sparql");
        assert_eq!(
            res.status(),
            reqwest::StatusCode::FORBIDDEN,
            "protected SPARQL update must return 403 Forbidden: {query}"
        );
    }

    let bnode_res = client
        .post(format!("{base}/api/v1/sparql"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "query": r#"INSERT DATA { GRAPH <urn:grafr:graph:semantic> { <urn:grafr:concept:x> <urn:grafr:p> _:b1 } }"#,
            "confirm_update": true,
        }))
        .send()
        .await
        .expect("POST /api/v1/sparql with blank node");
    assert_eq!(bnode_res.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_api_allows_cli_agent_dry_run_and_forbids_live_and_custom_cli_requests() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use grafr_core::daemon::protocol::DaemonMetadata;
    use grafr_core::daemon::server::{DaemonServerOptions, run_worktree_daemon_with_options};
    use grafr_core::scaffold::scaffold_worktree;
    use grafr_mcp::make_mcp_stdio_handler;
    use grafr_semantic::SemanticIndexer;
    use grafr_server::{ServerAdapters, make_http_router_factory_with_adapters};
    use grafr_test_support::{FakeLlmProvider, InMemorySecretStore};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    repo.write_file(
        "src/billing.rs",
        "pub fn invoice(id: &str) -> bool {\n    !id.is_empty()\n}\n",
    );
    scaffold_worktree(repo.path()).expect("scaffold worktree");
    let config_default = repo.read_file(".grafr/config.toml");

    let fake_llm = FakeLlmProvider::default().with_tokens_per_entity(80, 30);
    let adapters = ServerAdapters {
        llm_provider: Some(Arc::new(fake_llm.clone())),
        secret_store: Arc::new(InMemorySecretStore::new()),
    };

    let wt_path = repo.path().to_path_buf();
    let daemon_task = tokio::spawn(async move {
        let _ = run_worktree_daemon_with_options(
            &wt_path,
            DaemonServerOptions {
                indexer: Arc::new(SemanticIndexer::new()),
                http_router_factory: Some(make_http_router_factory_with_adapters(adapters)),
                mcp_stdio_handler: Some(make_mcp_stdio_handler()),
            },
        )
        .await;
    });

    let meta_path = repo.grafr_dir().join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    let meta: DaemonMetadata = loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(parsed) = serde_json::from_str::<DaemonMetadata>(&raw)
        {
            break parsed;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for daemon.json"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    let base = format!("http://127.0.0.1:{}", meta.port);
    let client = reqwest::Client::new();
    let cookie = format!("grafr_session={}", meta.token);

    // 1. Built-in CLI agents: dry_run=true allowed (200, cli_only=true, $0.0), live=false forbidden (403).
    for provider in ["claude-cli", "codex-cli", "agy", "opencode-cli"] {
        let dry_res = client
            .post(format!("{base}/api/v1/semantic/enrich"))
            .header(reqwest::header::COOKIE, &cookie)
            .json(&serde_json::json!({ "provider": provider, "dry_run": true }))
            .send()
            .await
            .expect("POST dry_run for CLI agent");
        assert_eq!(
            dry_res.status(),
            reqwest::StatusCode::OK,
            "provider={provider}"
        );
        let dry_json: serde_json::Value = dry_res.json().await.unwrap();
        assert_eq!(dry_json["provider"], provider);
        assert_eq!(dry_json["cli_only"], true);
        assert_eq!(dry_json["estimated_cost_usd"], 0.0);

        let live_res = client
            .post(format!("{base}/api/v1/semantic/enrich"))
            .header(reqwest::header::COOKIE, &cookie)
            .json(&serde_json::json!({ "provider": provider, "dry_run": false }))
            .send()
            .await
            .expect("POST live for CLI agent");
        assert_eq!(
            live_res.status(),
            reqwest::StatusCode::FORBIDDEN,
            "live HTTP execution must be 403 for provider={provider}"
        );
    }

    // 2. custom-cli is always 403 Forbidden for both dry_run=true and dry_run=false.
    for dry_run in [true, false] {
        let custom_res = client
            .post(format!("{base}/api/v1/semantic/enrich"))
            .header(reqwest::header::COOKIE, &cookie)
            .json(&serde_json::json!({ "provider": "custom-cli", "dry_run": dry_run }))
            .send()
            .await
            .expect("POST custom-cli");
        assert_eq!(custom_res.status(), reqwest::StatusCode::FORBIDDEN);
    }

    // 3. `.grafr/config.toml` configured with `provider = "agy"` (omitted `model`).
    repo.write_file(".grafr/config.toml", "[enrichment]\nprovider = \"agy\"\n");
    let cfg_dry = client
        .post(format!("{base}/api/v1/semantic/enrich"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({ "dry_run": true }))
        .send()
        .await
        .expect("POST config agy dry_run");
    assert_eq!(cfg_dry.status(), reqwest::StatusCode::OK);
    let cfg_dry_json: serde_json::Value = cfg_dry.json().await.unwrap();
    assert_eq!(cfg_dry_json["provider"], "agy");
    assert_eq!(cfg_dry_json["model"], "default");
    assert_eq!(cfg_dry_json["cli_only"], true);

    let cfg_live = client
        .post(format!("{base}/api/v1/semantic/enrich"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({ "dry_run": false }))
        .send()
        .await
        .expect("POST config agy live");
    assert_eq!(cfg_live.status(), reqwest::StatusCode::FORBIDDEN);

    // Explicit HTTP provider override still works when config defaults to `agy`.
    let ollama_override = client
        .post(format!("{base}/api/v1/semantic/enrich"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({ "provider": "ollama", "dry_run": false }))
        .send()
        .await
        .expect("POST explicit ollama override");
    assert_eq!(ollama_override.status(), reqwest::StatusCode::OK);
    assert_eq!(fake_llm.recorded_requests().len(), 1);

    // Restore default config for cleanliness.
    repo.write_file(".grafr/config.toml", config_default);
    daemon_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explorer_recursive_skos_hierarchy_summaries_search_flow_impact_source_and_brief() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    let outside_dir = tempfile::tempdir().expect("create sibling outside tempdir");
    let secret_file = outside_dir.path().join("outside_secret.txt");
    std::fs::write(&secret_file, "TOP_SECRET_DO_NOT_LEAK\n").expect("write outside secret");

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"explorer-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nsqlx = \"0.8\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\npub mod orders;\n");
    repo.write_file(
        "src/orders.rs",
        [
            "/// Validates that an order total is strictly positive.",
            "pub fn validate_order(cents: u64) -> bool {",
            "    cents > 0",
            "}",
            "",
            "pub fn submit_order(order_id: &str, cents: u64) -> bool {",
            "    let _q = sqlx::query(\"INSERT INTO orders (id, cents) VALUES ($1, $2)\");",
            "    !order_id.is_empty() && validate_order(cents)",
            "}",
            "",
            "pub fn helper_plain(x: u64) -> u64 {",
            "    x + 1",
            "}",
            "",
        ]
        .join("\n"),
    );
    repo.write_file(
        "src/api.rs",
        [
            "use axum::{Router, routing::post};",
            "use crate::orders::submit_order;",
            "",
            "/// Accepts incoming HTTP order creation requests.",
            "pub async fn create_order(order_id: &str) -> bool {",
            "    submit_order(order_id, 2500)",
            "}",
            "",
            "pub fn router() -> Router {",
            "    Router::new().route(\"/api/orders\", post(create_order))",
            "}",
            "",
        ]
        .join("\n"),
    );
    repo.write_file(
        "web/client.ts",
        "export async function checkoutOrder(orderId: string): Promise<Response> {\n  return fetch(\"/api/orders\", { method: \"POST\", body: orderId });\n}\n",
    );
    repo.write_file(
        "db/schema.sql",
        "CREATE TABLE orders (\n    id TEXT PRIMARY KEY,\n    cents BIGINT NOT NULL\n);\n",
    );

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret_file, repo.path().join("src/escape_link.rs"))
            .expect("create outside symlink inside repo");
    }

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token");
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let cookie = format!("grafr_session={token}");

    // Seed a 3-level SKOS hierarchy (`commerce` -> `orders` -> `order-validation`), a pure cycle
    // (`cycle-a` <-> `cycle-b`), curated/inferred concept definitions, alt labels, and binding rationales.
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
                <urn:grafr:concept:commerce> a skos:Concept ;
                    skos:prefLabel "Commerce" ;
                    skos:definition "End-to-end customer purchasing workflows." ;
                    skos:altLabel "storefront" ;
                    gr:curationState "curated" .
                <urn:grafr:concept:orders> a skos:Concept ;
                    skos:prefLabel "Order Processing" ;
                    skos:broader <urn:grafr:concept:commerce> ;
                    skos:altLabel "checkout" ;
                    gr:curationState "inferred" .
                <urn:grafr:concept:order-validation> a skos:Concept ;
                    skos:prefLabel "Order Validation" ;
                    skos:broader <urn:grafr:concept:orders> ;
                    skos:definition "Checks totals before accepting an order." ;
                    gr:curationState "inferred" .
                <urn:grafr:concept:cycle-a> a skos:Concept ;
                    skos:prefLabel "Cycle A" ;
                    skos:broader <urn:grafr:concept:cycle-b> ;
                    gr:curationState "inferred" .
                <urn:grafr:concept:cycle-b> a skos:Concept ;
                    skos:prefLabel "Cycle B" ;
                    skos:broader <urn:grafr:concept:cycle-a> ;
                    gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:b_submit> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/orders.rs#submit_order> ;
                    gr:boundConcept <urn:grafr:concept:orders> ;
                    gr:interfaceFingerprint "blake3:submit" ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" ;
                    rdfs:comment "Persists a validated customer order into the orders table." .
                <urn:grafr:binding:b_validate> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/orders.rs#validate_order> ;
                    gr:boundConcept <urn:grafr:concept:order-validation> ;
                    gr:interfaceFingerprint "blake3:validate" ;
                    gr:curationState "inferred" ;
                    gr:driftState "verified" ;
                    rdfs:comment "Ensures order amount is positive." .
                <urn:grafr:binding:b_create> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/api.rs#create_order> ;
                    gr:boundConcept <urn:grafr:concept:orders> ;
                    gr:interfaceFingerprint "blake3:create" ;
                    gr:curationState "inferred" ;
                    gr:driftState "verified" .
            }
        }
        "#,
    ])
    .assert_success();

    // 1. Recursive Level-1 SKOS hierarchy & cycle safety.
    let l1_roots: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=domain"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let root_nodes = l1_roots["nodes"].as_array().unwrap();
    let commerce_node = root_nodes
        .iter()
        .find(|n| n["id"] == "urn:grafr:concept:commerce")
        .expect("commerce root concept");
    assert_eq!(commerce_node["has_child_concepts"], true);
    assert_eq!(commerce_node["display_name"], "Commerce");
    assert_eq!(
        commerce_node["summary"],
        "End-to-end customer purchasing workflows."
    );
    assert_eq!(commerce_node["summary_source"], "curated");
    assert!(commerce_node["member_entity_count"].as_u64().unwrap() >= 3);
    assert!(
        !root_nodes
            .iter()
            .any(|n| n["id"] == "urn:grafr:concept:orders"),
        "child concept `orders` must roll up under root `commerce` at top level"
    );
    assert!(
        root_nodes
            .iter()
            .any(|n| n["id"] == "urn:grafr:concept:cycle-a"),
        "pure SKOS cycle must remain reachable at root Level 1"
    );

    let l1_orders: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=1&lens=domain&parent=urn:grafr:concept:commerce"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let orders_node = l1_orders["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "urn:grafr:concept:orders")
        .expect("orders child concept");
    assert_eq!(orders_node["has_child_concepts"], true);
    assert_eq!(orders_node["summary_source"], "synthesized");
    assert!(
        orders_node["broader_concepts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "urn:grafr:concept:commerce")
    );

    let l1_validation: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=1&lens=domain&parent=orders"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let val_node = l1_validation["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "urn:grafr:concept:order-validation")
        .expect("order-validation grandchild concept");
    assert!(!val_node["has_child_concepts"].as_bool().unwrap_or(false));
    assert_eq!(val_node["summary_source"], "inferred");

    // Recursive Level 2 drill-down from root `commerce` includes `src/orders.rs`.
    let l2_commerce: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=2&lens=domain&parent=urn:grafr:concept:commerce"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        l2_commerce["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "urn:grafr:entity:src/orders.rs")
    );

    // 2. Plain-English display_name, summary, and summary_source priority on Level 3.
    let l3_orders: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=3&parent=urn:grafr:entity:src/orders.rs"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let l3_orders_nodes = l3_orders["nodes"].as_array().unwrap();
    let submit_node = l3_orders_nodes
        .iter()
        .find(|n| n["id"] == "urn:grafr:entity:src/orders.rs#submit_order")
        .unwrap();
    assert_eq!(submit_node["display_name"], "Submit Order");
    assert_eq!(submit_node["summary_source"], "curated");
    assert_eq!(
        submit_node["summary"],
        "Persists a validated customer order into the orders table."
    );
    assert!(submit_node["start_line"].as_u64().unwrap() >= 1);

    let validate_node = l3_orders_nodes
        .iter()
        .find(|n| n["id"] == "urn:grafr:entity:src/orders.rs#validate_order")
        .unwrap();
    assert_eq!(validate_node["summary_source"], "inferred");
    assert_eq!(
        validate_node["summary"],
        "Ensures order amount is positive."
    );

    let plain_node = l3_orders_nodes
        .iter()
        .find(|n| n["id"] == "urn:grafr:entity:src/orders.rs#helper_plain")
        .unwrap();
    assert_eq!(plain_node["summary_source"], "synthesized");

    let l3_api: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=3&parent=urn:grafr:entity:src/api.rs"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let create_node = l3_api["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "urn:grafr:entity:src/api.rs#create_order")
        .unwrap();
    assert_eq!(create_node["summary_source"], "docstring");
    assert!(
        create_node["summary"]
            .as_str()
            .unwrap()
            .contains("Accepts incoming HTTP order creation requests.")
    );

    // 3. Global search ranking & navigation hints.
    let bad_scope = client
        .get(format!("{base}/api/v1/graph/search?q=order&scope=invalid"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_scope.status(), reqwest::StatusCode::BAD_REQUEST);

    let search_alt: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/search?q=checkout&scope=concept"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alt_hit = search_alt["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "urn:grafr:concept:orders")
        .expect("altLabel match for checkout");
    assert_eq!(alt_hit["navigation_level"], 1);
    assert_eq!(alt_hit["match_reason"], "Matched alternate label");

    let search_sym: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/search?q=orders%20submit&scope=symbol"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sym_hit = search_sym["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "urn:grafr:entity:src/orders.rs#submit_order")
        .expect("multi-token match for submit_order");
    assert_eq!(sym_hit["navigation_level"], 3);
    assert_eq!(sym_hit["parent_concept_iri"], "urn:grafr:concept:orders");
    assert_eq!(
        sym_hit["parent_module_iri"],
        "urn:grafr:entity:src/orders.rs"
    );

    // 4. Flow trace including cross-language HTTP & SQL ContractLink hops.
    let flow_res = client
        .get(format!(
            "{base}/api/v1/graph/flow?iri={}&direction=both&depth=3",
            "urn:grafr:entity:src/orders.rs%23submit_order"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(flow_res.status(), reqwest::StatusCode::OK);
    let flow: serde_json::Value = flow_res.json().await.unwrap();
    let flow_node_ids: Vec<&str> = flow["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(flow_node_ids.contains(&"urn:grafr:entity:src/api.rs#create_order"));
    assert!(flow_node_ids.contains(&"urn:grafr:entity:src/orders.rs#validate_order"));
    assert!(
        flow_node_ids.contains(&"urn:grafr:entity:web/client.ts#checkoutOrder"),
        "expected upstream cross-language HTTP caller in flow, got {flow_node_ids:?}"
    );
    assert!(
        flow_node_ids.contains(&"urn:grafr:entity:db/schema.sql#orders"),
        "expected downstream cross-language SQL DataStore in flow, got {flow_node_ids:?}"
    );
    assert!(
        flow["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "communicates_via"
                && !e["verb_label"].as_str().unwrap_or("").is_empty())
    );
    assert!(
        flow["upstream_steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["distance"].as_i64().unwrap() < 0)
    );
    assert!(
        flow["downstream_steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["distance"].as_i64().unwrap() > 0)
    );

    let flow_404 = client
        .get(format!(
            "{base}/api/v1/graph/flow?iri=urn:grafr:entity:missing.rs%23nope"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(flow_404.status(), reqwest::StatusCode::NOT_FOUND);

    // 5. Impact analysis & applicable SHACL guardrails.
    repo.run_grafr(&["shapes", "add-template", "no-circular-modules"])
        .assert_success();
    let impact: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/impact?iri={}&depth=3",
            "urn:grafr:entity:src/orders.rs%23validate_order"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(impact["direct_caller_count"].as_u64().unwrap() >= 1);
    assert!(impact["transitive_caller_count"].as_u64().unwrap() >= 2);
    assert!(
        matches!(impact["risk_level"].as_str(), Some("medium" | "high")),
        "expected medium/high risk level when endpoint is impacted, got {impact:#}"
    );
    assert!(
        impact["affected_endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["entity_iri"] == "urn:grafr:entity:src/api.rs#create_order")
    );
    assert!(
        impact["applicable_invariants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["shape_iri"]
                .as_str()
                .unwrap_or("")
                .contains("NoCircularModules"))
    );

    // 6. Path-confined source code peek (valid + 404 + traversal 403 + symlink escape 403).
    let src_ok = client
        .get(format!(
            "{base}/api/v1/entity/source?iri={}&context_lines=1",
            "urn:grafr:entity:src/orders.rs%23submit_order"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(src_ok.status(), reqwest::StatusCode::OK);
    let src_json: serde_json::Value = src_ok.json().await.unwrap();
    assert_eq!(src_json["repo_path"], "src/orders.rs");
    assert_eq!(src_json["language"], "rust");
    assert_eq!(src_json["truncated"], false);
    assert!(
        src_json["snippet"]
            .as_str()
            .unwrap()
            .contains("pub fn submit_order")
    );
    assert!(
        src_json["highlight_start_line"].as_u64().unwrap()
            <= src_json["highlight_end_line"].as_u64().unwrap()
    );

    let src_404 = client
        .get(format!(
            "{base}/api/v1/entity/source?iri=urn:grafr:entity:src/orders.rs%23nonexistent"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(src_404.status(), reqwest::StatusCode::NOT_FOUND);

    let src_sym_escape = client
        .get(format!(
            "{base}/api/v1/entity/source?iri={}",
            "urn:grafr:entity:src/escape_link.rs"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert!(
        matches!(
            src_sym_escape.status(),
            reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_FOUND
        ),
        "symlink escape must never return 200 OK, got {}",
        src_sym_escape.status()
    );

    // 7. Plan Brief REST endpoint & `grafr plan brief` CLI.
    repo.run_grafr(&[
        "plan",
        "add",
        "intent-spec",
        "--target",
        "urn:grafr:entity:src/orders.rs#submit_order",
        "--prompt",
        "Reject orders exceeding the daily credit limit.",
    ])
    .assert_success();
    repo.run_grafr(&[
        "plan",
        "add",
        "require-entity",
        "--kind",
        "Callable",
        "--repo-path",
        "src/limits.rs",
        "--name",
        "check_daily_limit",
        "--concept",
        "orders",
    ])
    .assert_success();

    let brief_res = client
        .get(format!("{base}/api/v1/plan/brief"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(brief_res.status(), reqwest::StatusCode::OK);
    let brief_json: serde_json::Value = brief_res.json().await.unwrap();
    assert_eq!(brief_json["active"], true);
    assert_eq!(brief_json["total_operations"], 2);
    let agent_prompt = brief_json["agent_prompt"].as_str().unwrap();
    for needle in [
        "get_reconciliation_plan",
        "get_semantic_context",
        "bind_change_operation",
        "verify_changes",
        "Reject orders exceeding the daily credit limit.",
        "check_daily_limit",
    ] {
        assert!(
            agent_prompt.contains(needle),
            "expected '{needle}' in agent_prompt:\n{agent_prompt}"
        );
    }
    let markdown_spec = brief_json["markdown_spec"].as_str().unwrap();
    assert!(markdown_spec.contains("# Change Specification"));
    assert!(markdown_spec.contains("## Standing Guardrails"));
    assert!(markdown_spec.contains("Reject orders exceeding the daily credit limit."));

    let cli_prompt_out = repo.run_grafr(&["plan", "brief", "--format", "prompt"]);
    let cli_prompt = cli_prompt_out.assert_success();
    assert!(cli_prompt.stdout.contains("get_reconciliation_plan"));
    assert!(
        cli_prompt
            .stdout
            .contains("Reject orders exceeding the daily credit limit.")
    );

    let cli_brief_json = repo
        .run_grafr(&["plan", "brief", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(cli_brief_json["active"], true);
    assert_eq!(cli_brief_json["total_operations"], 2);

    let bad_fmt = repo.run_grafr(&["plan", "brief", "--format", "xml"]);
    assert!(!bad_fmt.success);

    // 8. Flow `<150` visible-item cap on a wide fan-out hub.
    let mut fanout_rs = String::from("pub fn hub() -> u64 { 1 }\n");
    for i in 0..160 {
        fanout_rs.push_str(&format!("pub fn caller_{i:03}() -> u64 {{ hub() }}\n"));
    }
    repo.write_file("src/fanout.rs", fanout_rs);
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod fanout;\npub mod orders;\n",
    );
    repo.run_grafr(&["index"]).assert_success();

    let capped_flow: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/flow?iri={}&direction=upstream&depth=1",
            "urn:grafr:entity:src/fanout.rs%23hub"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fn_count = capped_flow["nodes"].as_array().unwrap().len();
    let fe_count = capped_flow["edges"].as_array().unwrap().len();
    assert!(fn_count + fe_count < 150);
    assert_eq!(capped_flow["truncated"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entity_source_blocks_path_traversal_and_symlink_escape_with_403() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use grafr_core::daemon::protocol::DaemonMetadata;
    use grafr_core::daemon::server::{DaemonServerOptions, run_worktree_daemon_with_options};
    use grafr_core::iri::{GR_NAMESPACE, GraphKind, RDF_TYPE_IRI};
    use grafr_core::scaffold::scaffold_worktree;
    use grafr_semantic::SemanticIndexer;
    use grafr_server::make_http_router_factory;
    use oxrdf::{Literal, NamedNode, Quad};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    let outside = tempfile::tempdir().expect("create outside tempdir");
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "PRIVATE_SECRET\n").unwrap();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"src-escape\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn ok() -> u32 { 42 }\n");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, repo.path().join("src/symlink_escape.rs")).unwrap();

    scaffold_worktree(repo.path()).expect("scaffold");
    let meta_path = repo.grafr_dir().join("daemon.json");

    struct InjectingIndexer {
        inner: SemanticIndexer,
    }
    impl grafr_core::daemon::server::WorktreeIndexer for InjectingIndexer {
        fn index_worktree(
            &self,
            worktree_root: &std::path::Path,
            store: &grafr_core::store::GrafrStore,
        ) -> Result<grafr_core::daemon::protocol::IndexSummary, String> {
            let report = self.inner.index_worktree(worktree_root, store)?;
            let actual_graph =
                oxrdf::GraphName::NamedNode(NamedNode::new_unchecked(GraphKind::Actual.iri()));
            let mut quads = store
                .collect_graph_quads(GraphKind::Actual)
                .map_err(|e| e.to_string())?;
            for (iri, path) in [
                ("urn:grafr:entity:trav", "../secret.txt"),
                ("urn:grafr:entity:nested_trav", "src/../../secret.txt"),
                ("urn:grafr:entity:sym", "src/symlink_escape.rs"),
            ] {
                let s = oxrdf::NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(iri));
                quads.push(Quad::new(
                    s.clone(),
                    NamedNode::new_unchecked(RDF_TYPE_IRI),
                    oxrdf::Term::NamedNode(NamedNode::new_unchecked(format!(
                        "{GR_NAMESPACE}CodeEntity"
                    ))),
                    actual_graph.clone(),
                ));
                quads.push(Quad::new(
                    s.clone(),
                    NamedNode::new_unchecked(RDF_TYPE_IRI),
                    oxrdf::Term::NamedNode(NamedNode::new_unchecked(format!(
                        "{GR_NAMESPACE}Module"
                    ))),
                    actual_graph.clone(),
                ));
                quads.push(Quad::new(
                    s,
                    NamedNode::new_unchecked(format!("{GR_NAMESPACE}repoPath")),
                    oxrdf::Term::Literal(Literal::new_simple_literal(path)),
                    actual_graph.clone(),
                ));
            }
            store
                .bulk_replace_actual_graph(&quads)
                .map_err(|e| e.to_string())?;
            Ok(report)
        }
    }

    let wt_path = repo.path().to_path_buf();
    let daemon_task = tokio::spawn(async move {
        let _ = run_worktree_daemon_with_options(
            &wt_path,
            DaemonServerOptions {
                indexer: Arc::new(InjectingIndexer {
                    inner: SemanticIndexer::new(),
                }),
                http_router_factory: Some(make_http_router_factory()),
                mcp_stdio_handler: None,
            },
        )
        .await;
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let meta: DaemonMetadata = loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(parsed) = serde_json::from_str::<DaemonMetadata>(&raw)
        {
            break parsed;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    };
    let base = format!("http://127.0.0.1:{}", meta.port);
    let client = reqwest::Client::new();
    let cookie = format!("grafr_session={}", meta.token);

    // Trigger indexing via IPC so injected traversal/symlink entities are loaded into `actual`.
    let idx_res = tokio::task::spawn_blocking({
        let wt = repo.path().to_path_buf();
        move || {
            grafr_core::daemon::client::DaemonClient::for_worktree(&wt).send_or_spawn(
                &std::path::PathBuf::from("grafr"),
                grafr_core::daemon::protocol::IpcRequest::IndexWorktree,
            )
        }
    })
    .await
    .expect("join IndexWorktree task");
    assert!(idx_res.is_ok(), "IndexWorktree failed: {idx_res:?}");

    // Valid indexed file works (200).
    let ok_res = client
        .get(format!(
            "{base}/api/v1/entity/source?iri=urn:grafr:entity:src/lib.rs%23ok"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_res.status(), reqwest::StatusCode::OK);

    // Traversal attempts must strictly return 403 Forbidden.
    for iri in ["urn:grafr:entity:trav", "urn:grafr:entity:nested_trav"] {
        let trav_res = client
            .get(format!("{base}/api/v1/entity/source?iri={iri}"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            trav_res.status(),
            reqwest::StatusCode::FORBIDDEN,
            "path traversal for {iri} must return 403 Forbidden"
        );
    }

    // Symlink escape must strictly return 403 Forbidden.
    #[cfg(unix)]
    {
        let sym_res = client
            .get(format!(
                "{base}/api/v1/entity/source?iri=urn:grafr:entity:sym"
            ))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            sym_res.status(),
            reqwest::StatusCode::FORBIDDEN,
            "symlink escape must return 403 Forbidden"
        );
    }

    let stop_root = repo.path().to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        grafr_core::daemon::client::DaemonClient::for_worktree(&stop_root).stop_no_spawn()
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(3), daemon_task).await;
}

#[tokio::test]
async fn unmapped_cluster_level2_excludes_modules_whose_child_symbols_are_all_bound() {
    let ws = TestWorkspace::new().expect("create workspace");
    let repo = ws.repo();
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"unmapped-l2-test\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file(
        "src/mapped.rs",
        "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { 2 }\n",
    );
    repo.write_file("src/unmapped.rs", "pub fn orphan() -> i32 { 3 }\n");
    repo.run_grafr(&["init"]).assert_success();

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token");
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let cookie = format!("grafr_session={token}");

    // Bind both child symbols of `src/mapped.rs`, leaving the wrapper Module IRI unbound (matching
    // `grafr enrich` behavior) and leaving `src/unmapped.rs#orphan` unbound.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:core> a skos:Concept ;
                    skos:prefLabel "Core" ;
                    gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:alpha> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/mapped.rs#alpha> ;
                    gr:boundConcept <urn:grafr:concept:core> ;
                    gr:curationState "inferred" ;
                    gr:driftState "verified" .
                <urn:grafr:binding:beta> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/mapped.rs#beta> ;
                    gr:boundConcept <urn:grafr:concept:core> ;
                    gr:curationState "inferred" ;
                    gr:driftState "verified" .
            }
        }
        "#,
    ])
    .assert_success();

    let res = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=2&lens=domain&parent=urn:grafr:cluster:unmapped:src"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .expect("GET unmapped L2 hierarchy");
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("unmapped L2 JSON");
    let in_scope_ids: Vec<&str> = body["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .filter(|n| n["in_parent_scope"].as_bool() == Some(true))
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(
        in_scope_ids.contains(&"urn:grafr:entity:src/unmapped.rs"),
        "expected genuinely unmapped module in scope, got {in_scope_ids:?}"
    );
    assert!(
        !in_scope_ids.contains(&"urn:grafr:entity:src/mapped.rs"),
        "fully-mapped module must NOT appear inside unmapped cluster scope, got {in_scope_ids:?}"
    );
}

#[tokio::test]
async fn hierarchy_supports_single_root_auto_unwrap_and_scoped_level2_without_neighbors() {
    let ws = TestWorkspace::new().expect("create workspace");
    let repo = ws.repo();
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"scoped-l2-test\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nserde = \"1\"\n",
    );
    repo.write_file(
        "src/billing.rs",
        "use crate::shared::helper;\npub fn charge() -> i32 { helper() }\n",
    );
    repo.write_file("src/shared.rs", "pub fn helper() -> i32 { 7 }\n");
    repo.run_grafr(&["init"]).assert_success();

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token");
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let cookie = format!("grafr_session={token}");

    // Seed single umbrella root -> two child capabilities.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:platform> a skos:Concept ;
                    skos:prefLabel "Platform Root" ;
                    gr:curationState "inferred" .
                <urn:grafr:concept:billing> a skos:Concept ;
                    skos:prefLabel "Billing" ;
                    skos:broader <urn:grafr:concept:platform> ;
                    gr:curationState "inferred" .
                <urn:grafr:concept:shared> a skos:Concept ;
                    skos:prefLabel "Shared Utils" ;
                    skos:broader <urn:grafr:concept:platform> ;
                    gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/billing.rs#charge> ;
                    gr:boundConcept <urn:grafr:concept:billing> ;
                    gr:curationState "inferred" ;
                    gr:driftState "verified" .
                <urn:grafr:binding:helper> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/shared.rs#helper> ;
                    gr:boundConcept <urn:grafr:concept:shared> ;
                    gr:curationState "inferred" ;
                    gr:driftState "verified" .
            }
        }
        "#,
    ])
    .assert_success();

    // 1. Without `auto_unwrap_single_root`, Level 1 returns the single root.
    let l1_raw: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=domain"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(l1_raw.get("unwrapped_root_label").is_none());
    assert!(
        l1_raw["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "urn:grafr:concept:platform")
    );

    // 2. With `auto_unwrap_single_root=true`, Level 1 unwraps straight to the child capabilities.
    let l1_unwrapped: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=1&lens=domain&auto_unwrap_single_root=true"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        l1_unwrapped["unwrapped_root_id"],
        "urn:grafr:concept:platform"
    );
    assert_eq!(l1_unwrapped["unwrapped_root_label"], "Platform Root");
    let unwrapped_ids: Vec<&str> = l1_unwrapped["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(unwrapped_ids.contains(&"urn:grafr:concept:billing"));
    assert!(unwrapped_ids.contains(&"urn:grafr:concept:shared"));
    assert!(!unwrapped_ids.contains(&"urn:grafr:concept:platform"));

    // 3. Level 2 with `include_neighbors=false` returns ONLY `src/billing.rs` (no `src/shared.rs` or externals).
    let l2_scoped: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=2&lens=domain&parent=urn:grafr:concept:billing&include_neighbors=false"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let scoped_ids: Vec<&str> = l2_scoped["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert_eq!(scoped_ids, vec!["urn:grafr:entity:src/billing.rs"]);

    // 4. Default Level 2 (`include_neighbors` omitted -> true) includes connected neighbor `src/shared.rs`.
    let l2_with_neighbors: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=2&lens=domain&parent=urn:grafr:concept:billing"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let neighbor_ids: Vec<&str> = l2_with_neighbors["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(neighbor_ids.contains(&"urn:grafr:entity:src/billing.rs"));
    assert!(neighbor_ids.contains(&"urn:grafr:entity:src/shared.rs"));
}

#[tokio::test]
async fn async_semantic_enrich_returns_202_and_status_endpoint_completes() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use grafr_core::daemon::protocol::DaemonMetadata;
    use grafr_core::daemon::server::{DaemonServerOptions, run_worktree_daemon_with_options};
    use grafr_core::scaffold::scaffold_worktree;
    use grafr_semantic::SemanticIndexer;
    use grafr_server::{ServerAdapters, make_http_router_factory_with_adapters};
    use grafr_test_support::{FakeLlmProvider, InMemorySecretStore};

    let ws = TestWorkspace::new().expect("create workspace");
    let repo = ws.repo();
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"async-enrich-test\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/billing.rs", "pub fn charge() -> i32 { 42 }\n");
    scaffold_worktree(repo.path()).expect("scaffold");

    let adapters = ServerAdapters {
        llm_provider: Some(Arc::new(FakeLlmProvider::default())),
        secret_store: Arc::new(InMemorySecretStore::new()),
    };
    let meta_path = repo.path().join(".grafr/daemon.json");
    let root = repo.path().to_path_buf();
    let daemon_task = tokio::spawn(async move {
        let _ = run_worktree_daemon_with_options(
            &root,
            DaemonServerOptions {
                indexer: Arc::new(SemanticIndexer::new()),
                http_router_factory: Some(make_http_router_factory_with_adapters(adapters)),
                mcp_stdio_handler: None,
            },
        )
        .await;
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let meta: DaemonMetadata = loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(parsed) = serde_json::from_str::<DaemonMetadata>(&raw)
        {
            break parsed;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    };
    let base = format!("http://127.0.0.1:{}", meta.port);
    let client = reqwest::Client::new();
    let cookie = format!("grafr_session={}", meta.token);

    let _ = tokio::task::spawn_blocking({
        let wt = repo.path().to_path_buf();
        move || {
            grafr_core::daemon::client::DaemonClient::for_worktree(&wt).send_or_spawn(
                &std::path::PathBuf::from("grafr"),
                grafr_core::daemon::protocol::IpcRequest::IndexWorktree,
            )
        }
    })
    .await;

    let res = client
        .post(format!("{base}/api/v1/semantic/enrich"))
        .header(reqwest::header::COOKIE, &cookie)
        .json(&serde_json::json!({ "dry_run": false, "async_job": true }))
        .send()
        .await
        .expect("POST async enrich");
    assert_eq!(res.status(), reqwest::StatusCode::ACCEPTED);
    let initial: serde_json::Value = res.json().await.unwrap();
    assert_eq!(initial["running"], true);

    let status_deadline = Instant::now() + Duration::from_secs(5);
    let final_status: serde_json::Value = loop {
        let s: serde_json::Value = client
            .get(format!("{base}/api/v1/semantic/enrich/status"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if s["running"] == false && s["phase"] == "completed" {
            break s;
        }
        assert!(
            Instant::now() < status_deadline,
            "async enrichment did not complete in time: {s}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(final_status["phase"], "completed");
    assert!(
        final_status["report"]["proposed_bindings_written"]
            .as_u64()
            .unwrap()
            >= 1
    );

    let stop_root = repo.path().to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        grafr_core::daemon::client::DaemonClient::for_worktree(&stop_root).stop_no_spawn()
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(3), daemon_task).await;
}

#[tokio::test]
async fn hierarchy_and_search_hide_unbound_test_and_fixture_files_by_default_until_include_tests_enabled()
 {
    let ws = TestWorkspace::new().expect("create workspace");
    let repo = ws.repo();
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"hide-tests-api\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/billing.rs", "pub fn charge() -> i32 { 1 }\n");
    repo.write_file(
        "tests/billing_test.rs",
        "pub fn billing_test_helper() -> i32 { 2 }\n",
    );
    repo.write_file(
        "tests/fixtures/sample.rs",
        "pub fn sample_fixture() -> i32 { 3 }\n",
    );
    repo.write_file(
        "tests/bound_test.rs",
        "pub fn bound_test_fn() -> i32 { 4 }\n",
    );
    repo.run_grafr(&["init"]).assert_success();

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token");
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let cookie = format!("grafr_session={token}");

    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:billing> a skos:Concept ;
                    skos:prefLabel "Billing" ;
                    gr:curationState "inferred" .
                <urn:grafr:concept:qa> a skos:Concept ;
                    skos:prefLabel "Quality Assurance" ;
                    gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:charge> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/billing.rs#charge> ;
                    gr:boundConcept <urn:grafr:concept:billing> ;
                    gr:curationState "inferred" ;
                    gr:driftState "verified" .
                <urn:grafr:binding:manifest> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:Cargo.toml> ;
                    gr:boundConcept <urn:grafr:concept:billing> ;
                    gr:curationState "inferred" ;
                    gr:driftState "verified" .
                <urn:grafr:binding:bound-test> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:tests/bound_test.rs#bound_test_fn> ;
                    gr:boundConcept <urn:grafr:concept:qa> ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" .
            }
        }
        "#,
    ])
    .assert_success();

    // 1. Default Level 1 hides unbound test/fixture files while keeping explicitly bound test visible.
    let l1_default: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=domain"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(l1_default["include_tests"], false);
    assert!(
        l1_default["filtered_test_count"].as_u64().unwrap() >= 2,
        "expected unbound test/fixture entities to be filtered: {l1_default}"
    );
    let default_nodes = l1_default["nodes"].as_array().unwrap();
    assert!(
        default_nodes
            .iter()
            .all(|n| n["kind"] != "unmapped_cluster"),
        "expected no unmapped_cluster when only tests/fixtures are unbound: {l1_default}"
    );
    assert!(
        default_nodes
            .iter()
            .any(|n| n["id"] == "urn:grafr:concept:qa"),
        "explicitly bound test file must remain visible even when include_tests=false: {l1_default}"
    );

    // 2. Opting into `include_tests=true` exposes `urn:grafr:cluster:unmapped:tests`.
    let l1_with_tests: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=1&lens=domain&include_tests=true"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(l1_with_tests["include_tests"], true);
    assert_eq!(l1_with_tests["filtered_test_count"], 0);
    assert!(
        l1_with_tests["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "urn:grafr:cluster:unmapped:tests"),
        "expected unmapped tests cluster when include_tests=true: {l1_with_tests}"
    );

    // 3. Search hides unbound test file by default and returns it with `include_tests=true`.
    let search_default: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/search?q=billing_test"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_default["total_matches"], 0, "{search_default}");

    let search_with_tests: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/search?q=billing_test&include_tests=true"
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        search_with_tests["total_matches"].as_u64().unwrap() >= 1,
        "{search_with_tests}"
    );

    let stop_root = repo.path().to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        grafr_core::daemon::client::DaemonClient::for_worktree(&stop_root).stop_no_spawn()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_cache_reuses_across_all_endpoints_and_invalidates_on_mutations() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use grafr_core::daemon::protocol::DaemonMetadata;
    use grafr_core::daemon::server::{DaemonServerOptions, run_worktree_daemon_with_options};
    use grafr_core::scaffold::scaffold_worktree;
    use grafr_mcp::make_mcp_stdio_handler;
    use grafr_semantic::SemanticIndexer;
    use grafr_server::{
        ServerAdapters, graph::shacl_cache_stats_for_worktree,
        make_http_router_factory_with_adapters,
    };
    use grafr_test_support::InMemorySecretStore;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"snap-cache-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod api;\npub mod billing;\n");
    repo.write_file(
        "src/billing.rs",
        "pub fn charge_order(cents: u64) -> bool {\n    cents > 0\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use crate::billing::charge_order;\n\n#[axum::post(\"/api/orders\")]\npub async fn create_order() -> bool {\n    charge_order(100)\n}\n",
    );

    scaffold_worktree(repo.path()).expect("scaffold");
    repo.git_commit_all("chore: scaffold");

    let adapters = ServerAdapters {
        llm_provider: None,
        secret_store: Arc::new(InMemorySecretStore::new()),
    };
    let wt_path = repo.path().to_path_buf();
    let daemon_task = tokio::spawn(async move {
        let _ = run_worktree_daemon_with_options(
            &wt_path,
            DaemonServerOptions {
                indexer: Arc::new(SemanticIndexer::new()),
                http_router_factory: Some(make_http_router_factory_with_adapters(adapters)),
                mcp_stdio_handler: Some(make_mcp_stdio_handler()),
            },
        )
        .await;
    });

    let meta_path = repo.grafr_dir().join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    let meta: DaemonMetadata = loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(parsed) = serde_json::from_str::<DaemonMetadata>(&raw)
        {
            break parsed;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for daemon.json"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    let base = format!("http://127.0.0.1:{}", meta.port);
    let client = reqwest::Client::new();

    let tpl_res = client
        .post(format!("{base}/api/v1/shapes/template"))
        .bearer_auth(&meta.token)
        .json(&serde_json::json!({ "template": "require-endpoint-concept" }))
        .send()
        .await
        .unwrap();
    assert_eq!(tpl_res.status(), reqwest::StatusCode::OK);

    let s0 = shacl_cache_stats_for_worktree(repo.path());

    // 1. First hierarchy call populates snapshot cache and records 1 SHACL miss.
    let h1: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=domain"))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s1 = shacl_cache_stats_for_worktree(repo.path());
    assert_eq!(s1.misses, s0.misses + 1);
    assert!(h1["nodes"].as_array().unwrap().iter().any(|n| {
        n["badges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "gate_failed")
    }));

    // 2. All other read endpoints must reuse the warm WorkspaceSnapshotCache entry (0 misses, +7 hits).
    for path in [
        "/api/v1/graph/search?q=charge",
        "/api/v1/graph/neighborhood?iri=urn:grafr:entity:src/api.rs%23create_order",
        "/api/v1/graph/flow?iri=urn:grafr:entity:src/api.rs%23create_order",
        "/api/v1/graph/impact?iri=urn:grafr:entity:src/billing.rs%23charge_order",
        "/api/v1/entity/source?iri=urn:grafr:entity:src/billing.rs%23charge_order",
        "/api/v1/plan",
        "/api/v1/plan/brief",
    ] {
        let res = client
            .get(format!("{base}{path}"))
            .bearer_auth(&meta.token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            reqwest::StatusCode::OK,
            "expected 200 OK for {path}"
        );
    }
    let s2 = shacl_cache_stats_for_worktree(repo.path());
    assert_eq!(
        s2.misses, s1.misses,
        "all read endpoints must reuse warm snapshot cache without re-running SHACL"
    );
    assert_eq!(
        s2.hits,
        s1.hits + 7,
        "expected 7 snapshot cache hits across search/neighborhood/flow/impact/source/plan/brief"
    );

    // 3. Plan mutation invalidates snapshot cache (`gen_desired`) and reflects immediately.
    let mut_res: serde_json::Value = client
        .post(format!("{base}/api/v1/plan/mutate"))
        .bearer_auth(&meta.token)
        .json(&serde_json::json!({
            "action": "intent_spec",
            "target_entity": "urn:grafr:entity:src/billing.rs#charge_order",
            "intent_prompt": "Reject zero-amount charges."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mut_res["plan"]["total_operations"], 1);

    let nb_after_plan: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/neighborhood?iri=urn:grafr:entity:src/billing.rs%23charge_order"
        ))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        nb_after_plan["active_change_operations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let brief_after_plan: serde_json::Value = client
        .get(format!("{base}/api/v1/plan/brief"))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(brief_after_plan["active"], true);

    // 4. Shape install invalidates both snapshot cache and invariants cache.
    let s_pre_shape = shacl_cache_stats_for_worktree(repo.path());
    let add_shape = client
        .post(format!("{base}/api/v1/shapes/template"))
        .bearer_auth(&meta.token)
        .json(&serde_json::json!({
            "template": "forbid-dependency",
            "from": "src/api.rs",
            "to": "src/billing.rs"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_shape.status(), reqwest::StatusCode::OK);

    let impact_after_shape: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/impact?iri=urn:grafr:entity:src/billing.rs%23charge_order"
        ))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s_post_shape = shacl_cache_stats_for_worktree(repo.path());
    assert_eq!(
        s_post_shape.misses,
        s_pre_shape.misses + 1,
        "installing a SHACL shape must invalidate snapshot + SHACL caches even within the same second"
    );
    assert!(
        impact_after_shape["applicable_invariants"]
            .as_array()
            .unwrap()
            .len()
            >= 2,
        "expected updated invariants cache after installing second shape: {impact_after_shape:#}"
    );

    // 5. Verification run bumps `verification_generation` and invalidates snapshot cache cleanly.
    let verify_res = client
        .post(format!("{base}/api/v1/verify/run"))
        .bearer_auth(&meta.token)
        .json(&serde_json::json!({ "allow_governance_edits": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(verify_res.status(), reqwest::StatusCode::OK);
    let s_post_verify_run = shacl_cache_stats_for_worktree(repo.path());
    let _ = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=2"))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap();
    let s_after_verify_read = shacl_cache_stats_for_worktree(repo.path());
    assert_eq!(
        s_after_verify_read.misses, s_post_verify_run.misses,
        "verification run with unchanged graphs should rebuild snapshot while hitting SHACL cache"
    );
    assert_eq!(s_after_verify_read.hits, s_post_verify_run.hits + 1);

    // 6. SPARQL update invalidates snapshot cache (`gen_vocabulary` / `gen_semantic`).
    let sparql_upd = client
        .post(format!("{base}/api/v1/sparql"))
        .bearer_auth(&meta.token)
        .json(&serde_json::json!({
            "query": r#"
                PREFIX gr: <https://grafr.dev/ontology/core#>
                PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
                INSERT DATA {
                    GRAPH <urn:grafr:graph:vocabulary> {
                        <urn:grafr:concept:orders> a skos:Concept ;
                            skos:prefLabel "Orders" ;
                            gr:curationState "curated" .
                    }
                    GRAPH <urn:grafr:graph:semantic> {
                        <urn:grafr:binding:b_create> a gr:SemanticBinding ;
                            gr:subjectEntity <urn:grafr:entity:src/api.rs#create_order> ;
                            gr:boundConcept <urn:grafr:concept:orders> ;
                            gr:interfaceFingerprint "blake3:ord" ;
                            gr:curationState "curated" ;
                            gr:driftState "verified" .
                    }
                }
            "#,
            "confirm_update": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sparql_upd.status(), reqwest::StatusCode::OK);
    let _ = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=domain"))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap();
    let s_after_sparql = shacl_cache_stats_for_worktree(repo.path());
    assert_eq!(
        s_after_sparql.misses,
        s_after_verify_read.misses + 1,
        "SPARQL update must invalidate snapshot + SHACL caches"
    );

    // 7. Source file edit synced via `plan?sync=true` invalidates snapshot cache (`gen_actual`).
    repo.write_file(
        "src/billing.rs",
        "pub fn charge_order(cents: u64) -> bool {\n    cents > 0\n}\n\npub fn refund_order(cents: u64) -> bool {\n    cents > 0\n}\n",
    );
    let sync_plan = client
        .get(format!("{base}/api/v1/plan?sync=true"))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap();
    assert_eq!(sync_plan.status(), reqwest::StatusCode::OK);
    let s_after_sync = shacl_cache_stats_for_worktree(repo.path());
    assert_eq!(
        s_after_sync.misses,
        s_after_sparql.misses + 1,
        "source file re-index must invalidate snapshot + SHACL caches"
    );
    let search_refund: serde_json::Value = client
        .get(format!("{base}/api/v1/graph/search?q=refund_order"))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        search_refund["total_matches"].as_u64().unwrap() >= 1,
        "expected refund_order in search after source edit: {search_refund:#}"
    );
    let src_peek: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/entity/source?iri=urn:grafr:entity:src/billing.rs%23refund_order"
        ))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        src_peek["snippet"]
            .as_str()
            .unwrap()
            .contains("refund_order")
    );

    let stop_root = repo.path().to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        grafr_core::daemon::client::DaemonClient::for_worktree(&stop_root).stop_no_spawn()
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(3), daemon_task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_cache_warm_latencies_on_300_plus_entities() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use grafr_core::daemon::protocol::DaemonMetadata;
    use grafr_core::daemon::server::{DaemonServerOptions, run_worktree_daemon_with_options};
    use grafr_core::scaffold::scaffold_worktree;
    use grafr_mcp::make_mcp_stdio_handler;
    use grafr_semantic::SemanticIndexer;
    use grafr_server::{ServerAdapters, make_http_router_factory_with_adapters};
    use grafr_test_support::InMemorySecretStore;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"perf-300-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    let mut lib_rs = String::new();
    for m in 0..12 {
        lib_rs.push_str(&format!("pub mod mod_{m:02};\n"));
        let mut mod_src = String::new();
        for f in 0..30 {
            if f > 0 {
                mod_src.push_str(&format!(
                    "pub fn compute_{m:02}_{f:02}(x: u64) -> u64 {{ compute_{m:02}_{prev:02}(x + 1) }}\n",
                    prev = f - 1
                ));
            } else if m > 0 {
                mod_src.push_str(&format!(
                    "pub fn compute_{m:02}_{f:02}(x: u64) -> u64 {{ crate::mod_{pm:02}::compute_{pm:02}_00(x + 1) }}\n",
                    pm = m - 1
                ));
            } else {
                mod_src.push_str(&format!(
                    "pub fn compute_{m:02}_{f:02}(x: u64) -> u64 {{ x + 1 }}\n"
                ));
            }
        }
        repo.write_file(format!("src/mod_{m:02}.rs"), mod_src);
    }
    repo.write_file("src/lib.rs", lib_rs);

    scaffold_worktree(repo.path()).expect("scaffold");
    repo.git_commit_all("chore: scaffold 360+ entity fixture");

    let adapters = ServerAdapters {
        llm_provider: None,
        secret_store: Arc::new(InMemorySecretStore::new()),
    };
    let wt_path = repo.path().to_path_buf();
    let daemon_task = tokio::spawn(async move {
        let _ = run_worktree_daemon_with_options(
            &wt_path,
            DaemonServerOptions {
                indexer: Arc::new(SemanticIndexer::new()),
                http_router_factory: Some(make_http_router_factory_with_adapters(adapters)),
                mcp_stdio_handler: Some(make_mcp_stdio_handler()),
            },
        )
        .await;
    });

    let meta_path = repo.grafr_dir().join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    let meta: DaemonMetadata = loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(parsed) = serde_json::from_str::<DaemonMetadata>(&raw)
        {
            break parsed;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for daemon.json"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    let base = format!("http://127.0.0.1:{}", meta.port);
    let client = reqwest::Client::new();

    // Cold warmup indexes 360+ functions + 13 modules and populates WorkspaceSnapshotCache.
    let t_cold = Instant::now();
    let warm_res = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=1&lens=domain"))
        .bearer_auth(&meta.token)
        .send()
        .await
        .unwrap();
    assert_eq!(warm_res.status(), reqwest::StatusCode::OK);
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    eprintln!("perf-300 cold hierarchy L1: {cold_ms:.2} ms");

    let mut timings = Vec::new();
    for (label, path) in [
        (
            "hierarchy_l1",
            "/api/v1/graph/hierarchy?level=1&lens=domain",
        ),
        (
            "hierarchy_l2",
            "/api/v1/graph/hierarchy?level=2&lens=domain",
        ),
        (
            "hierarchy_l3",
            "/api/v1/graph/hierarchy?level=3&parent=urn:grafr:entity:src/mod_00.rs",
        ),
        ("search", "/api/v1/graph/search?q=compute_05"),
        (
            "neighborhood",
            "/api/v1/graph/neighborhood?iri=urn:grafr:entity:src/mod_05.rs%23compute_05_10&hops=2",
        ),
        (
            "flow",
            "/api/v1/graph/flow?iri=urn:grafr:entity:src/mod_05.rs%23compute_05_10",
        ),
        (
            "impact",
            "/api/v1/graph/impact?iri=urn:grafr:entity:src/mod_05.rs%23compute_05_10",
        ),
        ("plan_brief", "/api/v1/plan/brief"),
    ] {
        let t = Instant::now();
        let res = client
            .get(format!("{base}{path}"))
            .bearer_auth(&meta.token)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK, "{label}");
        let body = res.bytes().await.unwrap();
        assert!(!body.is_empty());
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!("perf-300 warm {label}: {ms:.2} ms");
        timings.push((label, ms));
    }

    // Check hierarchy, search, and neighborhood warm bounds (generous for debug builds on shared CI).
    for (label, ms) in timings {
        if matches!(
            label,
            "hierarchy_l1" | "hierarchy_l2" | "hierarchy_l3" | "search" | "neighborhood"
        ) {
            assert!(
                ms < 200.0,
                "expected warm {label} latency < 200 ms, got {ms:.2} ms"
            );
        }
    }

    let stop_root = repo.path().to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        grafr_core::daemon::client::DaemonClient::for_worktree(&stop_root).stop_no_spawn()
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(3), daemon_task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graph_paths_and_overview_endpoints_enforce_auth_and_serve_manager_recipes() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"recipes-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nsqlx = \"0.8\"\n",
    );
    repo.write_file(
        "src/lib.rs",
        "pub mod api;\npub mod billing;\npub mod fulfillment;\n",
    );
    repo.write_file(
        "src/billing.rs",
        "pub async fn record_order(id: &str) -> bool {\n    let _q = sqlx::query(\"INSERT INTO orders (id) VALUES ($1)\");\n    !id.is_empty()\n}\n",
    );
    repo.write_file(
        "src/fulfillment.rs",
        "pub async fn mark_shipped(id: &str) -> bool {\n    let _q = sqlx::query(\"UPDATE orders SET status = 'shipped' WHERE id = $1\");\n    !id.is_empty()\n}\n",
    );
    repo.write_file(
        "src/api.rs",
        "use axum::{Router, routing::post};\nuse crate::billing::record_order;\n\n#[axum::post(\"/api/v1/orders\")]\npub async fn create_order(id: &str) -> bool {\n    record_order(id).await\n}\n\npub fn router() -> Router {\n    Router::new().route(\"/api/v1/orders\", post(create_order))\n}\n",
    );
    repo.write_file(
        "web/checkout.ts",
        "export async function submitOrder(id: string): Promise<Response> {\n  return fetch(\"/api/v1/orders\", { method: \"POST\", body: id });\n}\n",
    );
    repo.write_file(
        "db/schema.sql",
        "CREATE TABLE orders (\n    id TEXT PRIMARY KEY,\n    status TEXT\n);\n",
    );
    repo.write_file(
        "tests/orders_test.rs",
        "use crate::api::create_order;\n\n#[test]\nfn test_create_order() {\n    let _ = create_order(\"o1\");\n}\n",
    );

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();
    let port = serve_json["port"].as_u64().expect("port") as u16;
    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("daemon.json");
    let token = meta["token"].as_str().expect("token").to_string();
    let base = format!("http://127.0.0.1:{port}");

    repo.run_grafr(&["shapes", "add-template", "no-circular-modules"])
        .assert_success();

    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:checkout> a skos:Concept ;
                    skos:prefLabel "Web Checkout" ;
                    gr:curationState "curated" .
                <urn:grafr:concept:billing> a skos:Concept ;
                    skos:prefLabel "Billing" ;
                    gr:curationState "curated" .
                <urn:grafr:concept:fulfillment> a skos:Concept ;
                    skos:prefLabel "Fulfillment" ;
                    gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:b_web> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:web/checkout.ts> ;
                    gr:boundConcept <urn:grafr:concept:checkout> ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" .
                <urn:grafr:binding:b_bill> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/billing.rs> ;
                    gr:boundConcept <urn:grafr:concept:billing> ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" .
                <urn:grafr:binding:b_fulfill> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:src/fulfillment.rs> ;
                    gr:boundConcept <urn:grafr:concept:fulfillment> ;
                    gr:curationState "curated" ;
                    gr:driftState "verified" .
            }
        }
        "#,
    ])
    .assert_success();

    let client = reqwest::Client::new();

    // 1. Auth & Host/Origin enforcement on `/api/v1/graph/overview` and `/api/v1/graph/paths`.
    for path in [
        "/api/v1/graph/overview",
        "/api/v1/graph/paths?from=urn:grafr:concept:checkout&to=urn:grafr:entity:db/schema.sql%23orders",
    ] {
        let unauth = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(
            unauth.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "GET {path} must reject unauthenticated requests with 401"
        );

        let evil_origin = client
            .get(format!("{base}{path}"))
            .header("Origin", "https://evil.example")
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            evil_origin.status(),
            reqwest::StatusCode::FORBIDDEN,
            "GET {path} must reject evil Origin with 403"
        );

        let evil_host = send_raw_http_request(
            port,
            &format!(
                "GET {path} HTTP/1.1\r\nHost: evil.rebind.test:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert_eq!(
            parse_raw_http_status(&evil_host),
            403,
            "GET {path} must reject non-loopback Host with 403"
        );
    }

    // 2. GET /api/v1/graph/overview returns executive_summary, capabilities, data_access_matrix, vendor_footprint, guardrails.
    let overview_res = client
        .get(format!("{base}/api/v1/graph/overview"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(overview_res.status(), reqwest::StatusCode::OK);
    let overview: serde_json::Value = overview_res.json().await.unwrap();

    assert!(
        overview["executive_summary"]["total_capabilities"]
            .as_u64()
            .unwrap_or(0)
            >= 3
    );
    assert!(
        overview["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["pref_label"] == "Web Checkout")
    );
    let matrix = overview["data_access_matrix"]
        .as_array()
        .expect("data_access_matrix array");
    let orders_entry = matrix
        .iter()
        .find(|e| {
            e["data_store_name"] == "orders"
                || e["data_store_iri"]
                    .as_str()
                    .unwrap_or("")
                    .ends_with("#orders")
        })
        .expect("orders table in data_access_matrix");
    assert_eq!(
        orders_entry["multi_writer"], true,
        "orders table written by both billing and fulfillment must flag multi_writer=true: {orders_entry:#}"
    );
    assert!(orders_entry["writers"].as_array().unwrap().len() >= 2);
    assert!(
        overview["vendor_footprint"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["package_key"].as_str().unwrap_or("").contains("axum")),
        "expected cargo:axum in vendor_footprint"
    );
    assert!(
        !overview["guardrails"].as_array().unwrap().is_empty(),
        "expected SHACL guardrail in overview"
    );

    // 3. GET /api/v1/graph/paths validates empty params (400), missing target (404), and traces cross-language hops.
    let bad_paths = client
        .get(format!("{base}/api/v1/graph/paths?from=&to=x"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_paths.status(), reqwest::StatusCode::BAD_REQUEST);

    let missing_paths = client
        .get(format!(
            "{base}/api/v1/graph/paths?from=urn:grafr:concept:checkout&to=urn:grafr:entity:missing.rs%23nope"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(missing_paths.status(), reqwest::StatusCode::NOT_FOUND);

    let paths_res = client
        .get(format!(
            "{base}/api/v1/graph/paths?from=urn:grafr:concept:checkout&to=urn:grafr:entity:db/schema.sql%23orders&max_depth=6"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(paths_res.status(), reqwest::StatusCode::OK);
    let paths_json: serde_json::Value = paths_res.json().await.unwrap();
    assert_eq!(
        paths_json["found"], true,
        "expected cross-language path: {paths_json:#}"
    );
    let paths_arr = paths_json["paths"].as_array().unwrap();
    assert!(!paths_arr.is_empty());
    let first_steps = paths_arr[0]["steps"].as_array().unwrap();
    assert!(first_steps.len() >= 2);
    assert!(!paths_arr[0]["summary"].as_str().unwrap().is_empty());
    let highlights: Vec<&str> = paths_json["highlight_iris"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(highlights.contains(&"urn:grafr:concept:checkout"));
    assert!(highlights.contains(&"urn:grafr:entity:db/schema.sql#orders"));

    let _ = repo.run_grafr(&["daemon", "stop"]);
}
