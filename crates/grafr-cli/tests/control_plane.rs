use std::process::Command;

use grafr_test_support::TestWorkspace;
use oxrdf::{GraphName, NamedOrBlankNode, Term};
use oxttl::{TriGParser, TurtleParser};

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

#[test]
fn init_scaffolds_canonical_zero_blank_node_artifacts_and_gitignores_local_runtime() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    // Running `grafr init` outside a Git repository must fail cleanly.
    let outside = Command::new(ws.grafr_bin())
        .current_dir(ws.non_git_dir())
        .arg("init")
        .output()
        .expect("invoke grafr outside git");
    assert!(
        !outside.status.success(),
        "expected `grafr init` outside a Git repository to fail"
    );

    // Running `grafr init` inside the repository scaffolds all canonical `.grafr/` artifacts.
    repo.run_grafr(&["init"]).assert_success();

    let grafr_dir = repo.grafr_dir();
    assert!(grafr_dir.join("config.toml").is_file());
    assert!(grafr_dir.join("ontology.ttl").is_file());
    assert!(grafr_dir.join("vocabulary.ttl").is_file());
    assert!(grafr_dir.join("desired.trig").is_file());
    assert!(grafr_dir.join("shapes/architecture.shacl.ttl").is_file());
    assert!(grafr_dir.join("semantic").is_dir());

    // Verify closed structural Ontology (`ontology.ttl`) has zero blank nodes, sorted prefixes, and core classes.
    let ontology_raw = repo.read_file(".grafr/ontology.ttl");
    let ontology_triples = assert_no_blank_nodes_in_turtle("ontology.ttl", &ontology_raw);
    let prefix_lines: Vec<&str> = ontology_raw
        .lines()
        .filter(|line| line.starts_with("@prefix "))
        .collect();
    assert!(
        !prefix_lines.is_empty(),
        "ontology.ttl must declare canonical @prefix headers"
    );
    let mut sorted_prefixes = prefix_lines.clone();
    sorted_prefixes.sort_unstable();
    assert_eq!(
        prefix_lines, sorted_prefixes,
        "ontology.ttl @prefix declarations must be canonically sorted"
    );

    for required_term in [
        "https://grafr.dev/ontology/core#CodeEntity",
        "https://grafr.dev/ontology/core#Module",
        "https://grafr.dev/ontology/core#TypeDefinition",
        "https://grafr.dev/ontology/core#Callable",
        "https://grafr.dev/ontology/core#Endpoint",
        "https://grafr.dev/ontology/core#DataStore",
        "https://grafr.dev/ontology/core#ExternalSymbol",
        "https://grafr.dev/ontology/core#ArchitecturalRole",
        "https://grafr.dev/ontology/core#HttpHandler",
        "https://grafr.dev/ontology/core#Repository",
        "https://grafr.dev/ontology/core#EventPublisher",
        "https://grafr.dev/ontology/core#EventConsumer",
        "https://grafr.dev/ontology/core#StructuralRelation",
        "https://grafr.dev/ontology/core#SemanticBinding",
        "https://grafr.dev/ontology/core#ChangeOperation",
        "https://grafr.dev/ontology/core#RequireEntity",
        "https://grafr.dev/ontology/core#RequireRelation",
        "https://grafr.dev/ontology/core#ForbidRelation",
        "https://grafr.dev/ontology/core#IntentSpec",
    ] {
        assert!(
            ontology_triples.iter().any(|t| match &t.subject {
                NamedOrBlankNode::NamedNode(n) => n.as_str() == required_term,
                NamedOrBlankNode::BlankNode(_) => false,
            }),
            "ontology.ttl missing closed metamodel subject {required_term}"
        );
    }

    // Verify empty SKOS Domain Concept vocabulary (`vocabulary.ttl`) and empty Change Plan (`desired.trig`).
    let vocab_raw = repo.read_file(".grafr/vocabulary.ttl");
    let vocab_triples = assert_no_blank_nodes_in_turtle("vocabulary.ttl", &vocab_raw);
    assert!(
        vocab_triples.is_empty(),
        "initial vocabulary.ttl must contain zero domain triples"
    );

    let desired_raw = repo.read_file(".grafr/desired.trig");
    let desired_quads = assert_no_blank_nodes_in_trig("desired.trig", &desired_raw);
    assert!(
        desired_quads.is_empty(),
        "initial desired.trig must contain zero Change Operations at rest"
    );

    // Verify starter SHACL Architectural Invariants (`shapes/architecture.shacl.ttl`) is non-empty and zero-blank-node.
    let shapes_raw = repo.read_file(".grafr/shapes/architecture.shacl.ttl");
    let shapes_triples =
        assert_no_blank_nodes_in_turtle("shapes/architecture.shacl.ttl", &shapes_raw);
    assert!(
        !shapes_triples.is_empty(),
        "starter architecture.shacl.ttl must define valid zero-blank-node SHACL shapes"
    );

    // Verify local runtime cache/IPC artifacts (`db/`, `daemon.json`, `daemon.sock`) are ignored by Git,
    // while canonical `.grafr/` artifacts remain trackable.
    for ignored_rel in [".grafr/db/LOCK", ".grafr/daemon.json", ".grafr/daemon.sock"] {
        repo.git(&["check-ignore", "-q", ignored_rel])
            .assert_success();
    }
    for tracked_rel in [
        ".grafr/config.toml",
        ".grafr/ontology.ttl",
        ".grafr/vocabulary.ttl",
        ".grafr/desired.trig",
        ".grafr/shapes/architecture.shacl.ttl",
    ] {
        repo.git(&["check-ignore", "-q", tracked_rel])
            .assert_failure();
    }
}

#[test]
fn query_and_daemon_commands_connect_via_auto_spawned_worktree_daemon_without_rocksdb_contention() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();

    // `grafr init` must connect to/spawn the per-worktree daemon that exclusively opens `.grafr/db/`.
    assert!(repo.grafr_dir().join("db").is_dir());
    assert!(repo.grafr_dir().join("daemon.sock").exists());
    assert!(repo.grafr_dir().join("daemon.json").is_file());

    let status_json = repo
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(status_json["running"], true);
    let initial_pid = status_json["pid"].as_u64().expect("daemon pid") as u32;
    assert!(grafr_test_support::is_grafr_process_alive(initial_pid));

    // Query closed structural Ontology in `urn:grafr:graph:ontology`.
    let query = r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX owl: <http://www.w3.org/2002/07/owl#>
        SELECT ?cls WHERE {
            GRAPH <urn:grafr:graph:ontology> {
                ?cls a owl:Class .
            }
        }
        ORDER BY ?cls
    "#;
    let query_json = repo
        .run_grafr(&["query", "--format", "json", query])
        .assert_success()
        .stdout_json();
    let bindings = query_json["results"]["bindings"]
        .as_array()
        .expect("SPARQL JSON bindings array");
    let class_iris: Vec<&str> = bindings
        .iter()
        .map(|row| row["cls"]["value"].as_str().expect("cls IRI"))
        .collect();
    assert!(class_iris.contains(&"https://grafr.dev/ontology/core#CodeEntity"));
    assert!(class_iris.contains(&"https://grafr.dev/ontology/core#Module"));
    assert!(class_iris.contains(&"https://grafr.dev/ontology/core#SemanticBinding"));
    assert!(class_iris.contains(&"https://grafr.dev/ontology/core#ChangeOperation"));

    // Gracefully stop the daemon and verify `daemon status` reports stopped without re-spawning.
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    assert!(!grafr_test_support::is_grafr_process_alive(initial_pid));
    assert!(!repo.grafr_dir().join("daemon.sock").exists());
    assert!(!repo.grafr_dir().join("daemon.json").exists());

    let stopped_status = repo
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(stopped_status["running"], false);

    // Cold-start race test: spawn 16 concurrent `grafr query` invocations simultaneously when no daemon is running.
    let handles: Vec<_> = (0..16)
        .map(|_| {
            let repo_clone = repo.clone();
            std::thread::spawn(move || {
                repo_clone.run_grafr(&[
                    "query",
                    "--format",
                    "json",
                    "SELECT (COUNT(*) AS ?c) WHERE { GRAPH <urn:grafr:graph:ontology> { ?s ?p ?o } }",
                ])
            })
        })
        .collect();

    for h in handles {
        let out = h.join().expect("join concurrent query thread");
        out.assert_success();
        let res = out.stdout_json();
        let count: usize = res["results"]["bindings"][0]["c"]["value"]
            .as_str()
            .expect("count literal")
            .parse()
            .expect("integer count");
        assert!(count >= 30, "expected ontology triples, got {count}");
    }

    let post_race_status = repo
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json();
    assert_eq!(post_race_status["running"], true);
}

#[test]
fn write_through_mutations_enforce_zero_blank_nodes_canonical_sharding_and_cache_rebuild() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    repo.run_grafr(&["init"]).assert_success();

    // 1. Insert out-of-order Domain Concepts, multi-directory Semantic Bindings, and a Change Operation.
    let update = r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:payments> skos:prefLabel "Payments" ;
                    a skos:Concept ;
                    gr:curationState "curated" .
                <urn:grafr:concept:auth> gr:curationState "inferred" ;
                    skos:prefLabel "Authentication" ;
                    a skos:Concept .
            }
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:b2> gr:boundConcept <urn:grafr:concept:payments> ;
                    gr:subjectEntity <urn:grafr:entity:billing/checkout.rs#charge> ;
                    gr:interfaceFingerprint "blake3:1111" ;
                    gr:curationState "curated" ;
                    a gr:SemanticBinding .
                <urn:grafr:binding:b1> gr:subjectEntity <urn:grafr:entity:auth/login.rs#authenticate> ;
                    a gr:SemanticBinding ;
                    gr:boundConcept <urn:grafr:concept:auth> ;
                    gr:interfaceFingerprint "blake3:2222" ;
                    gr:curationState "inferred" .
                <urn:grafr:binding:b0> a gr:SemanticBinding ;
                    gr:subjectEntity <urn:grafr:entity:main.rs#main> ;
                    gr:boundConcept <urn:grafr:concept:auth> ;
                    gr:interfaceFingerprint "blake3:0000" ;
                    gr:curationState "inferred" .
            }
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:require-entity:op1> gr:intentPrompt "Add refund handler" ;
                    a gr:RequireEntity .
            }
        }
    "#;
    repo.run_grafr(&["sparql", "update", "--confirm", update])
        .assert_success();

    // Verify canonical zero-blank-node write-through files and top-level directory sharding.
    let vocab_triples =
        assert_no_blank_nodes_in_turtle("vocabulary.ttl", &repo.read_file(".grafr/vocabulary.ttl"));
    assert_eq!(vocab_triples.len(), 6);

    let desired_quads =
        assert_no_blank_nodes_in_trig("desired.trig", &repo.read_file(".grafr/desired.trig"));
    assert_eq!(desired_quads.len(), 2);

    let billing_quads = assert_no_blank_nodes_in_trig(
        "semantic/billing.trig",
        &repo.read_file(".grafr/semantic/billing.trig"),
    );
    assert_eq!(billing_quads.len(), 5);

    let auth_quads = assert_no_blank_nodes_in_trig(
        "semantic/auth.trig",
        &repo.read_file(".grafr/semantic/auth.trig"),
    );
    assert_eq!(auth_quads.len(), 5);

    let root_quads = assert_no_blank_nodes_in_trig(
        "semantic/root.trig",
        &repo.read_file(".grafr/semantic/root.trig"),
    );
    assert_eq!(root_quads.len(), 5);

    // 2. Reject anonymous blank nodes (`_:b0` / `[ ... ]`) and protected graph mutations (`ontology`, `actual`).
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        "PREFIX skos: <http://www.w3.org/2004/02/skos/core#> INSERT DATA { GRAPH <urn:grafr:graph:vocabulary> { _:anon a skos:Concept . } }",
    ])
    .assert_failure();

    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        "PREFIX owl: <http://www.w3.org/2002/07/owl#> INSERT DATA { GRAPH <urn:grafr:graph:ontology> { <https://grafr.dev/ontology/core#Rogue> a owl:Class . } }",
    ])
    .assert_failure();

    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        "PREFIX gr: <https://grafr.dev/ontology/core#> INSERT DATA { GRAPH <urn:grafr:graph:actual> { <urn:grafr:entity:fake.rs> a gr:Module . } }",
    ])
    .assert_failure();

    // Ensure failed blank-node update did not pollute vocabulary.ttl or the live store.
    let vocab_after_reject =
        assert_no_blank_nodes_in_turtle("vocabulary.ttl", &repo.read_file(".grafr/vocabulary.ttl"));
    assert_eq!(vocab_after_reject.len(), 6);

    // 3. Stop daemon, wipe disposable `.grafr/db/` cache, and confirm fresh daemon rebuilds from Git RDF files.
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    std::fs::remove_dir_all(repo.grafr_dir().join("db")).expect("delete disposable RocksDB cache");

    let count_bindings = repo
        .run_grafr(&[
            "query",
            "--format",
            "json",
            "PREFIX gr: <https://grafr.dev/ontology/core#> SELECT ?b WHERE { GRAPH <urn:grafr:graph:semantic> { ?b a gr:SemanticBinding } } ORDER BY ?b",
        ])
        .assert_success()
        .stdout_json();
    let binding_rows = count_bindings["results"]["bindings"]
        .as_array()
        .expect("bindings rows");
    assert_eq!(binding_rows.len(), 3);
}

#[test]
fn parallel_git_worktrees_isolate_caches_0600_metadata_and_auto_fallback_on_occupied_port() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let ws = TestWorkspace::new().expect("create test workspace");
    let wt_a = ws.add_worktree("alpha");
    let wt_b = ws.add_worktree("beta");

    // Verify default `config.toml` prefers port 7878, and pick a dedicated collision port so
    // parallel test threads never introduce nondeterminism while testing port fallback.
    let probe_listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve ephemeral port");
    let collision_port = probe_listener.local_addr().unwrap().port();
    drop(probe_listener);
    let collision_port_str = collision_port.to_string();

    wt_a.run_grafr_with_env(&["init"], &[("GRAFR_PREFERRED_PORT", &collision_port_str)])
        .assert_success();
    assert!(
        wt_a.read_file(".grafr/config.toml")
            .contains("preferred_port = 7878"),
        "default config.toml must prefer port 7878"
    );

    // Worktree B prefers the exact same port that Worktree A's daemon is now holding open on 127.0.0.1.
    wt_b.run_grafr_with_env(&["init"], &[("GRAFR_PREFERRED_PORT", &collision_port_str)])
        .assert_success();

    // Inspect `.grafr/daemon.json` permissions (`0600`) and distinct runtime metadata across worktrees.
    let meta_a_path = wt_a.grafr_dir().join("daemon.json");
    let meta_b_path = wt_b.grafr_dir().join("daemon.json");
    #[cfg(unix)]
    {
        let mode_a = std::fs::metadata(&meta_a_path)
            .expect("stat alpha daemon.json")
            .permissions()
            .mode()
            & 0o777;
        let mode_b = std::fs::metadata(&meta_b_path)
            .expect("stat beta daemon.json")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode_a, 0o600, "alpha daemon.json must have 0600 permissions");
        assert_eq!(mode_b, 0o600, "beta daemon.json must have 0600 permissions");
    }
    #[cfg(not(unix))]
    {
        assert!(meta_a_path.is_file());
        assert!(meta_b_path.is_file());
    }

    let meta_a: serde_json::Value =
        serde_json::from_str(&wt_a.read_file(".grafr/daemon.json")).expect("parse alpha daemon.json");
    let meta_b: serde_json::Value =
        serde_json::from_str(&wt_b.read_file(".grafr/daemon.json")).expect("parse beta daemon.json");

    let pid_a = meta_a["pid"].as_u64().expect("alpha pid") as u32;
    let pid_b = meta_b["pid"].as_u64().expect("beta pid") as u32;
    let port_a = meta_a["port"].as_u64().expect("alpha port") as u16;
    let port_b = meta_b["port"].as_u64().expect("beta port") as u16;
    let sock_a = meta_a["socket"].as_str().expect("alpha socket");
    let sock_b = meta_b["socket"].as_str().expect("beta socket");
    let token_a = meta_a["token"].as_str().expect("alpha token");
    let token_b = meta_b["token"].as_str().expect("beta token");

    assert_ne!(pid_a, pid_b, "parallel worktrees must run isolated daemon processes");
    assert_eq!(
        port_a, collision_port,
        "first worktree daemon must bind its preferred port when unoccupied"
    );
    assert_ne!(
        port_a, port_b,
        "second worktree daemon must automatically fall back to a free 127.0.0.1 port"
    );
    assert_ne!(sock_a, sock_b);
    assert_eq!(token_a.len(), 64);
    assert_eq!(token_b.len(), 64);
    assert_ne!(token_a, token_b);

    // Probe both bound `127.0.0.1:<port>` listeners: each accepts its own token and rejects the other's token.
    let send_http = |port: u16, bearer: Option<&str>| -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect loopback daemon port");
        let auth_header = bearer
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        write!(
            stream,
            "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth_header}Connection: close\r\n\r\n"
        )
        .expect("write HTTP probe");
        let mut resp = String::new();
        stream.read_to_string(&mut resp).expect("read HTTP probe");
        resp
    };

    assert!(send_http(port_a, Some(token_a)).starts_with("HTTP/1.1 200 OK"));
    assert!(send_http(port_a, Some(token_b)).starts_with("HTTP/1.1 401 Unauthorized"));
    assert!(send_http(port_b, Some(token_b)).starts_with("HTTP/1.1 200 OK"));
    assert!(send_http(port_b, None).starts_with("HTTP/1.1 401 Unauthorized"));

    // Mutate vocabulary in Worktree A and verify Worktree B's cache remains completely isolated,
    // and verify invoking `grafr query` from a nested subdirectory resolves Worktree A cleanly.
    wt_a.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        "PREFIX skos: <http://www.w3.org/2004/02/skos/core#> INSERT DATA { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:alpha-only> a skos:Concept . } }",
    ])
    .assert_success();

    let nested_dir = wt_a.path().join("crates/orders/src");
    std::fs::create_dir_all(&nested_dir).expect("create nested dir");
    let nested_out = Command::new(ws.grafr_bin())
        .current_dir(&nested_dir)
        .args([
            "query",
            "--json",
            "ASK { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:alpha-only> ?p ?o } }",
        ])
        .output()
        .expect("query from nested dir");
    assert!(nested_out.status.success());
    let nested_json: serde_json::Value =
        serde_json::from_slice(&nested_out.stdout).expect("parse nested ASK JSON");
    assert_eq!(nested_json["boolean"], true);
    assert!(
        !nested_dir.join(".grafr").exists(),
        "nested invocations must not create stray .grafr directories"
    );

    let beta_ask = wt_b
        .run_grafr(&[
            "query",
            "--json",
            "ASK { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:alpha-only> ?p ?o } }",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(beta_ask["boolean"], false);
}

#[test]
fn daemon_stays_alive_while_ipc_session_is_open_and_shuts_down_after_inactivity_via_env_or_config() {
    #[cfg(unix)]
    use std::os::unix::net::UnixStream;
    use std::thread;
    use std::time::{Duration, Instant};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo().clone().with_env("GRAFR_DAEMON_IDLE_TIMEOUT_MS", "250");

    repo.run_grafr(&["init"]).assert_success();
    let status = repo
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json();
    let pid = status["pid"].as_u64().expect("daemon pid") as u32;
    let socket_path = status["socket"]
        .as_str()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| repo.grafr_dir().join("daemon.sock"));

    // Hold an active IPC client stream open longer than the 250ms idle timeout.
    #[cfg(unix)]
    let held_client = UnixStream::connect(&socket_path).expect("connect active IPC client");
    #[cfg(windows)]
    let held_client = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&socket_path)
        .expect("connect active Named Pipe IPC client");
    thread::sleep(Duration::from_millis(420));
    assert!(
        grafr_test_support::is_grafr_process_alive(pid),
        "daemon must NOT shut down while an active IPC client remains connected"
    );

    // Once the last client disconnects, the daemon must shut down cleanly after inactivity.
    drop(held_client);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && grafr_test_support::is_grafr_process_alive(pid) {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !grafr_test_support::is_grafr_process_alive(pid),
        "daemon should have exited after 250ms of inactivity"
    );
    assert!(!repo.grafr_dir().join("daemon.sock").exists());
    assert!(!repo.grafr_dir().join("daemon.json").exists());

    // Now test `config.toml`-driven idle timeout (`[daemon] idle_timeout_ms = 220`) without env var override.
    let wt_cfg = ws.add_worktree("cfg-idle");
    wt_cfg.run_grafr(&["init"]).assert_success();
    let updated_cfg = wt_cfg
        .read_file(".grafr/config.toml")
        .replace("idle_timeout_secs = 900", "idle_timeout_secs = 900\nidle_timeout_ms = 220");
    wt_cfg.write_file(".grafr/config.toml", updated_cfg);

    // Re-running `grafr init` refreshes daemon config and canonical graphs in place.
    wt_cfg.run_grafr(&["init"]).assert_success();
    let cfg_status = wt_cfg
        .run_grafr(&["daemon", "status", "--json"])
        .assert_success()
        .stdout_json();
    let cfg_pid = cfg_status["pid"].as_u64().expect("cfg daemon pid") as u32;

    let cfg_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < cfg_deadline && grafr_test_support::is_grafr_process_alive(cfg_pid) {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !grafr_test_support::is_grafr_process_alive(cfg_pid),
        "daemon must honor dynamically reloaded [daemon] idle_timeout_ms from config.toml"
    );
}

#[test]
fn test_harness_drop_cleans_up_all_worktree_daemons_and_exposes_external_adapter_seams() {
    use grafr_core::adapters::{
        EnrichmentEntityInput, EnrichmentRequest, ExistingDomainConcept, GRAFR_KEYRING_SERVICE,
        LlmProvider, SecretStore, resolve_provider_credential,
    };
    use grafr_test_support::{FakeLlmProvider, InMemorySecretStore};

    // 1. Verify deterministic Drop cleanup of long-timeout (15-minute) background daemons across worktrees.
    let spawned_pids: Vec<u32> = {
        let inner_ws = TestWorkspace::new().expect("create inner workspace");
        let wt1 = inner_ws.add_worktree("cleanup-one");
        let wt2 = inner_ws.add_worktree("cleanup-two");

        let mut pids = Vec::new();
        for handle in [inner_ws.repo(), &wt1, &wt2] {
            handle.run_grafr(&["init"]).assert_success();
            let st = handle
                .run_grafr(&["daemon", "status", "--json"])
                .assert_success()
                .stdout_json();
            let pid = st["pid"].as_u64().expect("pid") as u32;
            assert!(grafr_test_support::is_grafr_process_alive(pid));
            pids.push(pid);
        }

        // Also verify embedded secrets in `.grafr/config.toml` are rejected at the CLI seam.
        wt1.write_file(
            ".grafr/config.toml",
            "[enrichment]\nprovider = \"openai\"\nmodel = \"gpt-5\"\napi_key = \"sk-leaked\"\n",
        );
        wt1.run_grafr(&["init"]).assert_failure();

        pids
    }; // `inner_ws` drops here!

    for pid in spawned_pids {
        assert!(
            !grafr_test_support::is_grafr_process_alive(pid),
            "TestWorkspace::drop leaked background daemon process pid={pid}"
        );
    }

    // 2. Verify `InMemorySecretStore` and `FakeLlmProvider` external-world adapter seams.
    let secrets = InMemorySecretStore::new().with_secret(
        GRAFR_KEYRING_SERVICE,
        "openai",
        "keyring-openai-secret",
    );
    assert_eq!(
        resolve_provider_credential("ollama", |_| Some("ignored".to_string()), &secrets).unwrap(),
        None,
        "local ollama requires zero credentials"
    );
    assert_eq!(
        resolve_provider_credential("openai", |_| None, &secrets).unwrap(),
        Some("keyring-openai-secret".to_string())
    );
    assert_eq!(
        resolve_provider_credential(
            "openai",
            |k| (k == "OPENAI_API_KEY").then(|| "env-openai-secret".to_string()),
            &secrets
        )
        .unwrap(),
        Some("env-openai-secret".to_string()),
        "environment variable must take precedence over keyring secret store"
    );
    secrets
        .delete_secret(GRAFR_KEYRING_SERVICE, "openai")
        .unwrap();
    assert_eq!(
        resolve_provider_credential("openai", |_| None, &secrets).unwrap(),
        None
    );

    let fake_llm = FakeLlmProvider::default().with_tokens_per_entity(100, 40);
    let req = EnrichmentRequest {
        existing_concepts: vec![ExistingDomainConcept {
            concept_iri: "urn:grafr:concept:billing".to_string(),
            pref_label: "Billing".to_string(),
            alt_labels: vec!["Invoicing".to_string()],
            broader_iris: vec![],
            definition: Some("Payment and billing workflows".to_string()),
        }],
        entities: vec![
            EnrichmentEntityInput {
                entity_iri: "urn:grafr:entity:src/billing/invoice.rs#issue".to_string(),
                entity_kind: "Callable".to_string(),
                repo_path: "src/billing/invoice.rs".to_string(),
                qualified_name: "issue".to_string(),
                signature: "pub fn issue(amount_cents: u64) -> Invoice".to_string(),
                interface_fingerprint: "blake3:aaaa".to_string(),
                outbound_resolved_relations: vec![],
            },
            EnrichmentEntityInput {
                entity_iri: "urn:grafr:entity:src/shipping/dispatch.rs#ship".to_string(),
                entity_kind: "Callable".to_string(),
                repo_path: "src/shipping/dispatch.rs".to_string(),
                qualified_name: "ship".to_string(),
                signature: "pub fn ship(order_id: &str)".to_string(),
                interface_fingerprint: "blake3:bbbb".to_string(),
                outbound_resolved_relations: vec![],
            },
        ],
    };

    let estimated = fake_llm.estimate_tokens(&req);
    assert_eq!(estimated.input_tokens, 215);
    assert_eq!(estimated.output_tokens, 80);

    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("build test runtime");
    let response = rt
        .block_on(fake_llm.induce_domain_semantics(&req))
        .expect("fake LLM enrichment");
    assert_eq!(response.usage, estimated);
    assert_eq!(
        response.proposed_concepts.len(),
        1,
        "existing Billing concept must be reused; only Shipping should be newly proposed"
    );
    assert_eq!(response.proposed_concepts[0].slug, "shipping");
    assert_eq!(response.proposed_bindings.len(), 2);
    assert_eq!(fake_llm.recorded_requests().len(), 1);
}

#[test]
fn canonical_rdf_files_are_byte_identical_across_insertion_orders_and_prune_empty_shards() {
    use grafr_core::iri::{
        change_operation_iri, code_entity_iri, domain_concept_iri, external_symbol_iri, module_iri,
        semantic_binding_iri, structural_relation_iri,
    };

    // Deterministic IRI scheme checks.
    assert_eq!(
        module_iri("./src\\billing/checkout.rs").as_str(),
        "urn:grafr:entity:src/billing/checkout.rs"
    );
    assert_eq!(
        code_entity_iri("billing/checkout.rs", "CheckoutService::charge").as_str(),
        "urn:grafr:entity:billing/checkout.rs#CheckoutService::charge"
    );
    assert_eq!(
        external_symbol_iri("cargo", "sqlx", Some("PgPool")).as_str(),
        "urn:grafr:ext:cargo:sqlx#PgPool"
    );
    assert_eq!(
        domain_concept_iri("Order Fulfillment").as_str(),
        "urn:grafr:concept:order-fulfillment"
    );
    let b1 = semantic_binding_iri(
        "urn:grafr:entity:billing/checkout.rs#charge",
        "urn:grafr:concept:payments",
    );
    let b1_again = semantic_binding_iri(
        "urn:grafr:entity:billing/checkout.rs#charge",
        "urn:grafr:concept:payments",
    );
    assert_eq!(b1, b1_again);
    assert_eq!(
        structural_relation_iri("urn:grafr:entity:a", "calls", "urn:grafr:entity:b"),
        structural_relation_iri("urn:grafr:entity:a", "calls", "urn:grafr:entity:b")
    );
    assert_eq!(
        change_operation_iri("RequireEntity", "billing::RefundService"),
        change_operation_iri("RequireEntity", "billing::RefundService")
    );

    // Permuted insertion order across two isolated worktrees must yield byte-for-byte identical RDF files.
    let ws = TestWorkspace::new().expect("create workspace");
    let wt_forward = ws.add_worktree("order-forward");
    let wt_reverse = ws.add_worktree("order-reverse");
    wt_forward.run_grafr(&["init"]).assert_success();
    wt_reverse.run_grafr(&["init"]).assert_success();

    wt_forward
        .run_grafr(&[
            "sparql",
            "update",
            "--confirm",
            r#"
            PREFIX gr: <https://grafr.dev/ontology/core#>
            PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
            INSERT DATA {
                GRAPH <urn:grafr:graph:vocabulary> {
                    <urn:grafr:concept:alpha> a skos:Concept ; skos:prefLabel "Alpha" .
                    <urn:grafr:concept:zeta> a skos:Concept ; skos:prefLabel "Zeta" .
                }
                GRAPH <urn:grafr:graph:semantic> {
                    <urn:grafr:binding:1> a gr:SemanticBinding ;
                        gr:subjectEntity <urn:grafr:entity:billing/a.rs#a> ;
                        gr:boundConcept <urn:grafr:concept:alpha> .
                    <urn:grafr:binding:2> a gr:SemanticBinding ;
                        gr:subjectEntity <urn:grafr:entity:billing/z.rs#z> ;
                        gr:boundConcept <urn:grafr:concept:zeta> .
                }
                GRAPH <urn:grafr:graph:desired> {
                    <urn:grafr:plan:op:1> a gr:RequireEntity ; gr:intentPrompt "First" .
                    <urn:grafr:plan:op:2> a gr:ForbidRelation ; gr:intentPrompt "Second" .
                }
            }
            "#,
        ])
        .assert_success();

    wt_reverse
        .run_grafr(&[
            "sparql",
            "update",
            "--confirm",
            r#"
            PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
            PREFIX gr: <https://grafr.dev/ontology/core#>
            INSERT DATA {
                GRAPH <urn:grafr:graph:desired> {
                    <urn:grafr:plan:op:2> gr:intentPrompt "Second" ; a gr:ForbidRelation .
                    <urn:grafr:plan:op:1> gr:intentPrompt "First" ; a gr:RequireEntity .
                }
                GRAPH <urn:grafr:graph:semantic> {
                    <urn:grafr:binding:2> gr:boundConcept <urn:grafr:concept:zeta> ;
                        gr:subjectEntity <urn:grafr:entity:billing/z.rs#z> ;
                        a gr:SemanticBinding .
                    <urn:grafr:binding:1> gr:boundConcept <urn:grafr:concept:alpha> ;
                        gr:subjectEntity <urn:grafr:entity:billing/a.rs#a> ;
                        a gr:SemanticBinding .
                }
                GRAPH <urn:grafr:graph:vocabulary> {
                    <urn:grafr:concept:zeta> skos:prefLabel "Zeta" ; a skos:Concept .
                    <urn:grafr:concept:alpha> skos:prefLabel "Alpha" ; a skos:Concept .
                }
            }
            "#,
        ])
        .assert_success();

    for rel_file in [
        ".grafr/vocabulary.ttl",
        ".grafr/desired.trig",
        ".grafr/semantic/billing.trig",
    ] {
        assert_eq!(
            wt_forward.read_file(rel_file),
            wt_reverse.read_file(rel_file),
            "{rel_file} must be byte-for-byte identical regardless of insertion order"
        );
    }

    // Clearing semantic bindings for `billing` must remove the empty `billing.trig` shard from disk.
    wt_forward
        .run_grafr(&[
            "sparql",
            "update",
            "--confirm",
            "CLEAR GRAPH <urn:grafr:graph:semantic>",
        ])
        .assert_success();
    assert!(
        !wt_forward
            .grafr_dir()
            .join("semantic/billing.trig")
            .exists(),
        "stale empty semantic shard billing.trig must be pruned on write-through"
    );
}
