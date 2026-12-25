use grafr_test_support::TestWorkspace;

fn extract_attr_paths(html: &str, tag_prefix: &str, attr_name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let needle = format!("{attr_name}=\"");
    for segment in html.split('<') {
        let trimmed = segment.trim_start();
        if !trimmed
            .to_ascii_lowercase()
            .starts_with(&tag_prefix.to_ascii_lowercase())
        {
            continue;
        }
        let Some(tag_body) = trimmed.split('>').next() else {
            continue;
        };
        if let Some(start) = tag_body.find(&needle) {
            let after = &tag_body[start + needle.len()..];
            if let Some(end) = after.find('"') {
                out.push(after[..end].to_string());
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_embeds_production_studio_spa_bundle_immutable_assets_and_operates_end_to_end() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"studio-e2e\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\n",
    );
    repo.write_file("src/lib.rs", "pub mod checkout;\n");
    repo.write_file(
        "src/checkout.rs",
        "#[axum::post(\"/api/checkout\")]\npub async fn submit_checkout(total_cents: u64) -> bool {\n    total_cents > 0\n}\n",
    );

    let serve_json = repo
        .run_grafr(&["serve", "--no-open", "--json"])
        .assert_success()
        .stdout_json();

    let port = serve_json["port"].as_u64().expect("daemon port") as u16;
    let launch_url = serve_json["url"].as_str().expect("launch URL");
    let (_, hash_fragment) = launch_url
        .split_once("#token=")
        .expect("launch URL must contain #token=... fragment");
    let token = hash_fragment.trim();
    assert!(!token.is_empty(), "launch token must not be empty");

    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();

    // 1. `GET /` serves the embedded production Vite HTML bundle (not the bare bootstrap placeholder)
    // with `text/html` and `Cache-Control: no-cache`.
    let index_res = client
        .get(format!("{base}/"))
        .send()
        .await
        .expect("GET / embedded SPA index");
    assert_eq!(index_res.status(), reqwest::StatusCode::OK);
    let index_ct = index_res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(
        index_ct.contains("text/html"),
        "expected text/html on GET /, got '{index_ct}'"
    );
    let index_cc = index_res
        .headers()
        .get(reqwest::header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert_eq!(index_cc, "no-cache");

    let html = index_res.text().await.expect("read index.html");
    assert!(
        html.to_ascii_lowercase().contains("<!doctype html>"),
        "expected HTML5 doctype:\n{html}"
    );
    assert!(
        !html.contains("data-grafr-studio=\"bootstrap\""),
        "expected real embedded Vite bundle rather than BootstrapSpaAssets placeholder:\n{html}"
    );

    let script_srcs: Vec<String> = extract_attr_paths(&html, "script", "src")
        .into_iter()
        .filter(|p| p.starts_with("/assets/") && p.ends_with(".js"))
        .collect();
    assert!(
        !script_srcs.is_empty(),
        "expected <script type=\"module\" src=\"/assets/...js\"> in Vite bundle HTML:\n{html}"
    );
    assert!(
        html.contains("type=\"module\""),
        "expected ES module script tag in Vite bundle HTML:\n{html}"
    );

    let stylesheet_hrefs: Vec<String> = extract_attr_paths(&html, "link", "href")
        .into_iter()
        .filter(|p| p.starts_with("/assets/") && p.ends_with(".css"))
        .collect();
    assert!(
        !stylesheet_hrefs.is_empty(),
        "expected <link rel=\"stylesheet\" href=\"/assets/...css\"> in Vite bundle HTML:\n{html}"
    );

    // 2. Every referenced `/assets/*.js` and `/assets/*.css` file is served from the single compiled
    // binary with `200 OK`, accurate MIME types, and `immutable` Cache-Control.
    for js_path in &script_srcs {
        let js_res = client
            .get(format!("{base}{js_path}"))
            .send()
            .await
            .expect("GET embedded JS asset");
        assert_eq!(
            js_res.status(),
            reqwest::StatusCode::OK,
            "JS asset {js_path} must return 200 OK"
        );
        let ct = js_res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.contains("javascript"),
            "expected application/javascript or text/javascript on {js_path}, got '{ct}'"
        );
        let cc = js_res
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            cc.contains("immutable"),
            "expected immutable Cache-Control on {js_path}, got '{cc}'"
        );
        let js_body = js_res.text().await.expect("read JS body");
        assert!(
            js_body.len() > 1024,
            "embedded JS bundle {js_path} appears unexpectedly small ({} bytes)",
            js_body.len()
        );
    }

    let mut combined_css = String::new();
    for css_path in &stylesheet_hrefs {
        let css_res = client
            .get(format!("{base}{css_path}"))
            .send()
            .await
            .expect("GET embedded CSS asset");
        assert_eq!(
            css_res.status(),
            reqwest::StatusCode::OK,
            "CSS asset {css_path} must return 200 OK"
        );
        let ct = css_res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.contains("text/css"),
            "expected text/css on {css_path}, got '{ct}'"
        );
        let cc = css_res
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            cc.contains("immutable"),
            "expected immutable Cache-Control on {css_path}, got '{cc}'"
        );
        let css_body = css_res.text().await.expect("read CSS body");
        assert!(
            !css_body.trim().is_empty(),
            "embedded CSS asset {css_path} must be non-empty"
        );
        combined_css.push_str(&css_body);
        combined_css.push('\n');
    }
    assert!(
        combined_css.contains(".react-flow") && combined_css.contains(".c4-node-card"),
        "embedded CSS bundle must include both @xyflow/react and Grafr Studio styles"
    );

    // Extensionless client-side SPA routes fall back to embedded `index.html`, whereas missing `/assets/*` 404s.
    let fallback_res = client
        .get(format!("{base}/studio/drilldown"))
        .send()
        .await
        .expect("GET SPA fallback route");
    assert_eq!(fallback_res.status(), reqwest::StatusCode::OK);
    assert_eq!(fallback_res.text().await.expect("fallback text"), html);

    let missing_asset = client
        .get(format!("{base}/assets/does-not-exist-999.js"))
        .send()
        .await
        .expect("GET missing asset");
    assert_eq!(missing_asset.status(), reqwest::StatusCode::NOT_FOUND);

    // 3. End-to-end `#token=...` -> `POST /api/v1/auth/session` cookie bootstrap -> `GET /api/v1/graph/hierarchy`!
    let auth_res = client
        .post(format!("{base}/api/v1/auth/session"))
        .header("Origin", &base)
        .json(&serde_json::json!({ "token": token }))
        .send()
        .await
        .expect("POST /api/v1/auth/session");
    assert_eq!(auth_res.status(), reqwest::StatusCode::OK);
    let set_cookie = auth_res
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header");
    let cookie_pair = set_cookie
        .split(';')
        .next()
        .expect("grafr_session cookie kv")
        .to_string();

    let hier_res = client
        .get(format!("{base}/api/v1/graph/hierarchy?level=2&lens=domain"))
        .header(reqwest::header::COOKIE, &cookie_pair)
        .send()
        .await
        .expect("GET /api/v1/graph/hierarchy via session cookie");
    assert_eq!(hier_res.status(), reqwest::StatusCode::OK);
    let hier_json: serde_json::Value = hier_res.json().await.expect("hierarchy JSON");
    assert_eq!(hier_json["level"], 2);
    let node_ids: Vec<&str> = hier_json["nodes"]
        .as_array()
        .expect("nodes array")
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(
        node_ids.contains(&"urn:grafr:entity:src/checkout.rs"),
        "expected indexed checkout module in Level 2 hierarchy, got {node_ids:?}"
    );
    assert!(
        hier_json["total_visible_items"].as_u64().unwrap_or(999) < 150,
        "hierarchy slice must stay strictly under 150 visible items"
    );

    // 4. Verify Studio plan mutation, SHACL template installation, and SPARQL `matched_iris`
    // work seamlessly over the same cookie-authenticated Studio session.
    let tpl_res = client
        .post(format!("{base}/api/v1/shapes/template"))
        .header("Origin", &base)
        .header(reqwest::header::COOKIE, &cookie_pair)
        .json(&serde_json::json!({ "template": "no-circular-modules" }))
        .send()
        .await
        .expect("POST /api/v1/shapes/template via session cookie");
    assert_eq!(tpl_res.status(), reqwest::StatusCode::OK);

    let plan_res = client
        .post(format!("{base}/api/v1/plan/mutate"))
        .header("Origin", &base)
        .header(reqwest::header::COOKIE, &cookie_pair)
        .json(&serde_json::json!({
            "action": "require_entity",
            "entity_kind": "Callable",
            "repo_path": "src/checkout.rs",
            "qualified_name": "refund_checkout",
            "intent_prompt": "Refund settled checkout transaction"
        }))
        .send()
        .await
        .expect("POST /api/v1/plan/mutate via session cookie");
    assert_eq!(plan_res.status(), reqwest::StatusCode::OK);

    let l3_res: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/graph/hierarchy?level=3&parent=urn:grafr:entity:src/checkout.rs"
        ))
        .header(reqwest::header::COOKIE, &cookie_pair)
        .send()
        .await
        .expect("GET Level 3 hierarchy with planned_entity")
        .json()
        .await
        .expect("Level 3 JSON");
    assert!(
        l3_res["nodes"]
            .as_array()
            .expect("L3 nodes")
            .iter()
            .any(|n| n["kind"] == "planned_entity" && n["label"] == "refund_checkout"),
        "expected unrealized RequireEntity placeholder in Level 3 Studio slice, got {l3_res:#}"
    );

    let sparql_res: serde_json::Value = client
        .post(format!("{base}/api/v1/sparql"))
        .header("Origin", &base)
        .header(reqwest::header::COOKIE, &cookie_pair)
        .json(&serde_json::json!({
            "query": "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?e WHERE { GRAPH <urn:grafr:graph:actual> { ?e a gr:Endpoint . } }",
            "confirm_update": false
        }))
        .send()
        .await
        .expect("POST /api/v1/sparql")
        .json()
        .await
        .expect("SPARQL JSON");
    let matched: Vec<&str> = sparql_res["matched_iris"]
        .as_array()
        .expect("matched_iris")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        matched.contains(&"urn:grafr:entity:src/checkout.rs#submit_checkout"),
        "expected submit_checkout Endpoint IRI in SPARQL matched_iris, got {matched:?}"
    );
}
