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
        assert_eq!(
            mode_a, 0o600,
            "alpha daemon.json must have 0600 permissions"
        );
        assert_eq!(mode_b, 0o600, "beta daemon.json must have 0600 permissions");
    }
    #[cfg(not(unix))]
    {
        assert!(meta_a_path.is_file());
        assert!(meta_b_path.is_file());
    }

    let meta_a: serde_json::Value = serde_json::from_str(&wt_a.read_file(".grafr/daemon.json"))
        .expect("parse alpha daemon.json");
    let meta_b: serde_json::Value = serde_json::from_str(&wt_b.read_file(".grafr/daemon.json"))
        .expect("parse beta daemon.json");

    let pid_a = meta_a["pid"].as_u64().expect("alpha pid") as u32;
    let pid_b = meta_b["pid"].as_u64().expect("beta pid") as u32;
    let port_a = meta_a["port"].as_u64().expect("alpha port") as u16;
    let port_b = meta_b["port"].as_u64().expect("beta port") as u16;
    let sock_a = meta_a["socket"].as_str().expect("alpha socket");
    let sock_b = meta_b["socket"].as_str().expect("beta socket");
    let token_a = meta_a["token"].as_str().expect("alpha token");
    let token_b = meta_b["token"].as_str().expect("beta token");

    assert_ne!(
        pid_a, pid_b,
        "parallel worktrees must run isolated daemon processes"
    );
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
        let mut stream =
            TcpStream::connect(("127.0.0.1", port)).expect("connect loopback daemon port");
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
fn daemon_stays_alive_while_ipc_session_is_open_and_shuts_down_after_inactivity_via_env_or_config()
{
    #[cfg(unix)]
    use std::os::unix::net::UnixStream;
    use std::thread;
    use std::time::{Duration, Instant};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws
        .repo()
        .clone()
        .with_env("GRAFR_DAEMON_IDLE_TIMEOUT_MS", "250");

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
    let updated_cfg = wt_cfg.read_file(".grafr/config.toml").replace(
        "idle_timeout_secs = 900",
        "idle_timeout_secs = 900\nidle_timeout_ms = 220",
    );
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
                doc_summary: None,
                outbound_resolved_relations: vec![],
            },
            EnrichmentEntityInput {
                entity_iri: "urn:grafr:entity:src/shipping/dispatch.rs#ship".to_string(),
                entity_kind: "Callable".to_string(),
                repo_path: "src/shipping/dispatch.rs".to_string(),
                qualified_name: "ship".to_string(),
                signature: "pub fn ship(order_id: &str)".to_string(),
                interface_fingerprint: "blake3:bbbb".to_string(),
                doc_summary: None,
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

fn send_raw_http_probe(port: u16, raw_request: &str) -> String {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    let mut stream =
        TcpStream::connect(("127.0.0.1", port)).expect("connect loopback daemon TCP port");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .expect("set read timeout");
    stream
        .write_all(raw_request.as_bytes())
        .expect("write raw HTTP request");
    stream.flush().expect("flush raw HTTP request");
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response
}

fn parse_http_status_code(raw_response: &str) -> u16 {
    let first_line = raw_response.lines().next().unwrap_or("");
    first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("malformed HTTP status line: '{first_line}'\n{raw_response}"))
        .parse::<u16>()
        .unwrap_or_else(|e| panic!("invalid status code in '{first_line}': {e}"))
}

#[test]
fn exact_port_host_origin_pinning_and_authenticated_delete_session() {
    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();
    assert!(
        repo.grafr_dir().join("queries").is_dir(),
        "scaffold_worktree must create .grafr/queries/ idempotently"
    );

    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let port = meta["port"].as_u64().expect("daemon port") as u16;
    let token = meta["token"].as_str().expect("daemon token");
    let other_port = if port == 7999 { 7998 } else { 7999 };

    // Cross-port and portless loopback `Host` headers must be rejected with 403 even with valid Bearer auth.
    for bad_host in [
        format!("127.0.0.1:{other_port}"),
        format!("localhost:{other_port}"),
        format!("[::1]:{other_port}"),
        "127.0.0.1".to_string(),
        "localhost".to_string(),
    ] {
        let resp = send_raw_http_probe(
            port,
            &format!(
                "GET /health HTTP/1.1\r\nHost: {bad_host}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert_eq!(
            parse_http_status_code(&resp),
            403,
            "Host '{bad_host}' on daemon port {port} must return 403 Forbidden:\n{resp}"
        );
    }

    // Cross-port and portless loopback `Origin` headers must also return 403 Forbidden.
    for bad_origin in [
        format!("http://127.0.0.1:{other_port}"),
        format!("http://localhost:{other_port}"),
        format!("http://[::1]:{other_port}"),
        "http://127.0.0.1".to_string(),
        "http://localhost".to_string(),
    ] {
        let resp = send_raw_http_probe(
            port,
            &format!(
                "POST /api/v1/auth/session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {bad_origin}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            ),
        );
        assert_eq!(
            parse_http_status_code(&resp),
            403,
            "Origin '{bad_origin}' on daemon port {port} must return 403 Forbidden:\n{resp}"
        );
    }

    // Exact-port `127.0.0.1`, `localhost`, and `[::1]` Host + Origin remain allowed.
    for (good_host, good_origin) in [
        (
            format!("127.0.0.1:{port}"),
            format!("http://127.0.0.1:{port}"),
        ),
        (
            format!("localhost:{port}"),
            format!("http://localhost:{port}"),
        ),
        (format!("[::1]:{port}"), format!("http://[::1]:{port}")),
    ] {
        let resp = send_raw_http_probe(
            port,
            &format!(
                "GET /health HTTP/1.1\r\nHost: {good_host}\r\nOrigin: {good_origin}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert_eq!(
            parse_http_status_code(&resp),
            200,
            "Host '{good_host}' + Origin '{good_origin}' must return 200 OK:\n{resp}"
        );
    }

    // `DELETE /api/v1/auth/session` must require authentication (401 without token/cookie, 200 with auth).
    let unauth_delete = send_raw_http_probe(
        port,
        &format!(
            "DELETE /api/v1/auth/session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert_eq!(
        parse_http_status_code(&unauth_delete),
        401,
        "unauthenticated DELETE /api/v1/auth/session must return 401 Unauthorized:\n{unauth_delete}"
    );

    let auth_delete = send_raw_http_probe(
        port,
        &format!(
            "DELETE /api/v1/auth/session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert_eq!(
        parse_http_status_code(&auth_delete),
        200,
        "authenticated DELETE /api/v1/auth/session must return 200 OK:\n{auth_delete}"
    );
}

#[test]
fn sequential_port_fallback_probes_preferred_plus_one_through_sixty_four() {
    use std::net::TcpListener;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    // Reserve a contiguous triple `(p, p+1, p+2)` in a non-ephemeral range so `p+2` is predictable.
    let mut held_listeners: Option<(u16, TcpListener, TcpListener)> = None;
    for candidate in (19100u16..19600u16).step_by(3) {
        if let (Ok(l0), Ok(l1), Ok(l2)) = (
            TcpListener::bind(("127.0.0.1", candidate)),
            TcpListener::bind(("127.0.0.1", candidate + 1)),
            TcpListener::bind(("127.0.0.1", candidate + 2)),
        ) {
            drop(l2);
            held_listeners = Some((candidate, l0, l1));
            break;
        }
    }
    let (preferred_port, _hold0, _hold1) = held_listeners
        .expect("find 3 consecutive free loopback ports for sequential fallback test");

    repo.run_grafr_with_env(
        &["init"],
        &[("GRAFR_PREFERRED_PORT", &preferred_port.to_string())],
    )
    .assert_success();

    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let bound_port = meta["port"].as_u64().expect("bound port") as u16;
    assert_eq!(
        bound_port,
        preferred_port + 2,
        "expected sequential port fallback from {preferred_port} -> +1 -> +2, got {bound_port}"
    );
}

#[test]
fn foreground_serve_disables_idle_timeout_and_cleans_up_socket_and_metadata_on_ctrl_c() {
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&["daemon", "stop"]).assert_success();

    // Configure an aggressive 120ms idle timeout to prove `--foreground` disables idle shutdown.
    let updated_cfg = repo.read_file(".grafr/config.toml").replace(
        "idle_timeout_secs = 900",
        "idle_timeout_secs = 900\nidle_timeout_ms = 120",
    );
    repo.write_file(".grafr/config.toml", updated_cfg);

    let mut child = Command::new(ws.grafr_bin())
        .current_dir(repo.path())
        .env("GRAFR_DAEMON_IDLE_TIMEOUT_MS", "120")
        .args(["serve", "--foreground", "--no-open", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn foreground grafr serve");
    let child_pid = child.id();

    let meta_path = repo.grafr_dir().join("daemon.json");
    let sock_path = repo.grafr_dir().join("daemon.sock");
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let meta: serde_json::Value = loop {
        if let Ok(raw) = std::fs::read_to_string(&meta_path)
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw)
            && parsed["pid"].as_u64() == Some(u64::from(child_pid))
            && sock_path.exists()
        {
            break parsed;
        }
        if let Some(status) = child.try_wait().expect("poll foreground serve child") {
            let out = child
                .wait_with_output()
                .expect("collect failed child output");
            panic!(
                "foreground `grafr serve` exited unexpectedly ({status}):\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        assert!(
            Instant::now() < ready_deadline,
            "timed out waiting for foreground `grafr serve` metadata & socket"
        );
        thread::sleep(Duration::from_millis(20));
    };

    // Wait longer than the 120ms idle timeout and confirm foreground server remains alive.
    thread::sleep(Duration::from_millis(400));
    assert!(
        child.try_wait().expect("poll foreground child").is_none(),
        "foreground `grafr serve` must disable idle timeout and remain running"
    );

    let port = meta["port"].as_u64().expect("port") as u16;
    let token = meta["token"].as_str().expect("token");
    let health = send_raw_http_probe(
        port,
        &format!(
            "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert_eq!(parse_http_status_code(&health), 200);

    #[cfg(unix)]
    {
        let sig_out = Command::new("kill")
            .args(["-INT", &child_pid.to_string()])
            .output()
            .expect("send SIGINT to foreground grafr serve");
        assert!(sig_out.status.success(), "kill -INT failed: {sig_out:?}");

        let exit_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().expect("wait for Ctrl-C exit") {
                assert!(
                    status.success(),
                    "foreground `grafr serve` should exit cleanly on Ctrl-C, got {status}"
                );
                break;
            }
            assert!(
                Instant::now() < exit_deadline,
                "foreground `grafr serve` did not exit promptly after SIGINT"
            );
            thread::sleep(Duration::from_millis(20));
        }

        assert!(
            !sock_path.exists(),
            "Ctrl-C graceful teardown must remove .grafr/daemon.sock"
        );
        assert!(
            !meta_path.exists(),
            "Ctrl-C graceful teardown must remove .grafr/daemon.json"
        );
    }

    #[cfg(not(unix))]
    {
        repo.run_grafr(&["daemon", "stop"]).assert_success();
        let _ = child.wait();
        assert!(!meta_path.exists());
    }
}

#[test]
fn full_toml_secret_validation_secret_cli_status_mcp_eof_and_store_update_safety() {
    use grafr_core::config::GrafrConfig;
    use grafr_core::store::GrafrStore;
    use std::io::Write;
    use std::process::Stdio;

    // 1. Full-TOML secret-like key rejection across arbitrary tables and endpoint query parameters.
    for invalid_toml in [
        "[project]\napi_key = \"sk-leak\"\n",
        "[daemon]\nauth = \"secret\"\n",
        "[verification]\ntoken = \"ghp_123\"\n",
        "[custom]\npassword = \"hunter2\"\n",
        "[custom.nested]\nbearer_header = \"xyz\"\n",
        "credential = \"top-level\"\n",
        "[enrichment]\nprovider = \"gemini\"\nmodel = \"gemini-2.5-flash\"\nendpoint = \"https://generativelanguage.googleapis.com/v1beta?key=AIzaFake\"\n",
        "[enrichment]\nprovider = \"openai\"\nmodel = \"gpt-4o-mini\"\nendpoint = \"https://api.openai.com/v1?foo=bar&api_key=sk-123\"\n",
        "[enrichment]\nprovider = \"openai\"\nmodel = \"gpt-4o-mini\"\nendpoint = \"https://api.openai.com/v1?token=tok\"\n",
    ] {
        assert!(
            GrafrConfig::parse_toml(invalid_toml, "test.toml").is_err(),
            "expected config secret validation to reject:\n{invalid_toml}"
        );
    }

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"core-hardening\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write_file("src/lib.rs", "pub fn ok() -> bool { true }\n");
    repo.run_grafr(&["init"]).assert_success();

    // 2. CLI `grafr secret status` and `grafr secret set` input hygiene.
    let secret_val = "sk-test-secret-never-leak-98765";
    let status_out = repo
        .run_grafr_with_env(
            &["secret", "status", "--json"],
            &[("OPENAI_API_KEY", secret_val)],
        )
        .assert_success()
        .clone();
    assert!(
        !status_out.stdout.contains(secret_val) && !status_out.stderr.contains(secret_val),
        "`grafr secret status` must never echo secret values"
    );
    let status_json = status_out.stdout_json();
    let providers = status_json["providers"]
        .as_array()
        .expect("providers array in secret status");
    let openai = providers
        .iter()
        .find(|p| p["provider"] == "openai")
        .expect("openai entry");
    assert_eq!(openai["configured"], true);
    assert_eq!(openai["source"], "env");
    let ollama = providers
        .iter()
        .find(|p| p["provider"] == "ollama")
        .expect("ollama entry");
    assert_eq!(ollama["required"], false);

    // Passing `ollama` or empty stdin to `grafr secret set` fails cleanly without CLI secret arg.
    repo.run_grafr(&["secret", "set", "ollama"])
        .assert_failure();
    let empty_set = Command::new(ws.grafr_bin())
        .current_dir(repo.path())
        .args(["secret", "set", "openai"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn grafr secret set openai")
        .wait_with_output()
        .expect("wait empty secret set");
    assert!(
        !empty_set.status.success(),
        "empty stdin must fail `grafr secret set`"
    );

    // 3. Piped one-shot `grafr mcp` client (closes stdin immediately before response arrives) still receives full reply.
    let mut mcp_child = Command::new(ws.grafr_bin())
        .current_dir(repo.path())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn grafr mcp");
    {
        let mut stdin = mcp_child.stdin.take().expect("mcp child stdin");
        stdin
            .write_all(
                br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"oneshot-eof","version":"0.1.0"}}}"#,
            )
            .expect("write MCP initialize");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush MCP initialize");
        // Drop stdin immediately -> triggers EOF before server replies!
    }
    let mcp_out = mcp_child
        .wait_with_output()
        .expect("wait piped grafr mcp output");
    let mcp_stdout = String::from_utf8_lossy(&mcp_out.stdout);
    let mcp_stderr = String::from_utf8_lossy(&mcp_out.stderr);
    assert!(
        mcp_out.status.success(),
        "piped `grafr mcp` failed:\nstdout: {mcp_stdout}\nstderr: {mcp_stderr}"
    );
    assert!(
        mcp_stdout.contains("\"id\":1") && mcp_stdout.contains("\"serverInfo\""),
        "piped `grafr mcp` must receive full JSON-RPC initialize response after stdin EOF, got:\n{mcp_stdout}"
    );

    // 4. Static rejection of protected/wildcard SPARQL update targets + read-only actual in WHERE + write-through rollback.
    for forbidden_update in [
        "CLEAR ALL",
        "CLEAR NAMED",
        "CLEAR DEFAULT",
        "DROP ALL",
        "INSERT DATA { <urn:x> <urn:y> <urn:z> . }",
        "WITH <urn:grafr:graph:actual> DELETE { ?s ?p ?o } WHERE { ?s ?p ?o }",
        "DELETE { GRAPH ?g { ?s ?p ?o } } WHERE { GRAPH ?g { ?s ?p ?o } }",
    ] {
        repo.run_grafr(&["sparql", "update", "--confirm", forbidden_update])
            .assert_failure();
    }

    // String literals mentioning `CLEAR ALL` or `actual` inside a mutable graph must NOT be falsely rejected,
    // and reading `graph:actual` in `WHERE` while inserting into `graph:semantic` must succeed.
    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA {
            GRAPH <urn:grafr:graph:vocabulary> {
                <urn:grafr:concept:core> a skos:Concept ; skos:prefLabel "Core" ; gr:curationState "curated" .
            }
            GRAPH <urn:grafr:graph:desired> {
                <urn:grafr:plan:op:lit> a gr:RequireEntity ;
                    gr:intentPrompt "Documentation note: never run CLEAR ALL on urn:grafr:graph:actual" .
            }
        }
        "#,
    ])
    .assert_success();

    repo.run_grafr(&[
        "sparql",
        "update",
        "--confirm",
        r#"
        PREFIX gr: <https://grafr.dev/ontology/core#>
        INSERT {
            GRAPH <urn:grafr:graph:semantic> {
                <urn:grafr:binding:mod-core> a gr:SemanticBinding ;
                    gr:subjectEntity ?m ;
                    gr:boundConcept <urn:grafr:concept:core> ;
                    gr:curationState "curated" .
            }
        }
        WHERE {
            GRAPH <urn:grafr:graph:actual> { ?m a gr:Module }
        }
        "#,
    ])
    .assert_success();

    // Stop daemon and verify direct store rollback when `.grafr/` write-through fails on disk.
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let grafr_dir = repo.grafr_dir();
        let orig_mode = std::fs::metadata(&grafr_dir)
            .expect("stat .grafr")
            .permissions()
            .mode();
        std::fs::set_permissions(&grafr_dir, std::fs::Permissions::from_mode(0o555))
            .expect("make .grafr read-only");
        let is_read_only = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(grafr_dir.join(".probe_ro"))
            .is_err();
        if is_read_only {
            let store = GrafrStore::open_worktree(repo.path()).expect("open GrafrStore");
            let err = store.execute_confirmed_update(
                "PREFIX skos: <http://www.w3.org/2004/02/skos/core#> INSERT DATA { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:rollback-test> a skos:Concept . } }",
            );
            assert!(err.is_err(), "write-through failure must return Err");
            let ask_json = store
                .execute_query(
                    "ASK { GRAPH <urn:grafr:graph:vocabulary> { <urn:grafr:concept:rollback-test> ?p ?o } }",
                    grafr_core::store::SparqlOutputFormat::Json,
                )
                .expect("query after rollback");
            let parsed: serde_json::Value = serde_json::from_str(&ask_json).unwrap();
            assert_eq!(
                parsed["boolean"], false,
                "Oxigraph must roll back mutation when disk write-through fails"
            );
        } else {
            let _ = std::fs::remove_file(grafr_dir.join(".probe_ro"));
        }
        std::fs::set_permissions(&grafr_dir, std::fs::Permissions::from_mode(orig_mode))
            .expect("restore .grafr permissions");
    }

    // 5. `GrafrStore::apply_incremental_actual_diff` and `invalidate_actual_quad_count` keep `quad_counts().actual` exact.
    {
        use grafr_core::iri::{ACTUAL_GRAPH_IRI, RDF_TYPE_IRI, gr_node};
        use oxrdf::NamedNode;

        let store = GrafrStore::open_worktree(repo.path()).expect("reopen GrafrStore");
        let base_count = store.quad_counts().expect("base quad_counts").actual;
        let q_new = oxrdf::Quad::new(
            NamedNode::new_unchecked("urn:grafr:entity:src/inc.rs"),
            NamedNode::new_unchecked(RDF_TYPE_IRI),
            gr_node("Module"),
            NamedNode::new_unchecked(ACTUAL_GRAPH_IRI),
        );
        store
            .apply_incremental_actual_diff(&[], &[&q_new], base_count + 1)
            .expect("apply_incremental_actual_diff insert");
        assert_eq!(
            store.quad_counts().expect("cached post-diff counts").actual,
            base_count + 1
        );
        store.invalidate_actual_quad_count();
        assert_eq!(
            store.quad_counts().expect("recomputed counts").actual,
            base_count + 1
        );
        store
            .apply_incremental_actual_diff(&[&q_new], &[], base_count)
            .expect("apply_incremental_actual_diff remove");
        assert_eq!(
            store.quad_counts().expect("post-remove counts").actual,
            base_count
        );
    }
}

#[test]
fn daemon_stop_flushes_rocksdb_wal_and_waits_for_in_flight_indexing_without_lock_contention() {
    use std::path::Path;
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use grafr_core::daemon::client::DaemonClient;
    use grafr_core::daemon::protocol::{IndexSummary, IpcRequest};
    use grafr_core::daemon::server::{
        DaemonServerOptions, WorktreeIndexer, run_worktree_daemon_with_options,
    };
    use grafr_core::store::GrafrStore;

    struct SlowIndexer {
        entered_tx: mpsc::Sender<()>,
        sleep_dur: Duration,
    }

    impl WorktreeIndexer for SlowIndexer {
        fn index_worktree(
            &self,
            _worktree_root: &Path,
            store: &GrafrStore,
        ) -> Result<IndexSummary, String> {
            let _ = self.entered_tx.send(());
            thread::sleep(self.sleep_dur);
            Ok(IndexSummary {
                graphs: store.quad_counts().map_err(|e| e.to_string())?,
                ..IndexSummary::default()
            })
        }
    }

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();

    // 1. Verify `grafr init` + `grafr index` + `grafr daemon stop` flushes RocksDB WAL (< 1 MiB)
    // and records `actual_quads.blake3` so cold reopen skips rewriting unchanged `actual`.
    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&["index"]).assert_success();
    assert!(
        repo.grafr_dir().join("db/actual_quads.blake3").is_file(),
        "index must persist actual_quads.blake3 inside .grafr/db/"
    );
    repo.run_grafr(&["daemon", "stop"]).assert_success();

    let mut total_wal_bytes = 0u64;
    for entry in std::fs::read_dir(repo.grafr_dir().join("db")).expect("read .grafr/db") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) == Some("log") {
            total_wal_bytes += std::fs::metadata(&path).expect("stat wal").len();
        }
    }
    assert!(
        total_wal_bytes < 1024 * 1024,
        "expected flushed WAL (< 1 MiB) after graceful daemon stop, got {total_wal_bytes} bytes"
    );

    let cold_ask = repo
        .run_grafr(&[
            "query",
            "--json",
            "ASK { GRAPH <urn:grafr:graph:ontology> { ?s ?p ?o } }",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(cold_ask["boolean"], true);
    repo.run_grafr(&["daemon", "stop"]).assert_success();

    // 2. Start an in-process daemon whose `IndexWorktree` sleeps past the 2s drain timeout (2.5s),
    // call `stop_no_spawn()` while it holds `state.store.lock()`, and verify `stop_no_spawn()`
    // waits until RocksDB closes so an immediate `grafr query` hits zero `db/LOCK` contention.
    let wt_slow = ws.add_worktree("slow-stop");
    wt_slow.run_grafr(&["init"]).assert_success();
    wt_slow.run_grafr(&["daemon", "stop"]).assert_success();

    let (entered_tx, entered_rx) = mpsc::channel();
    let wt_path = wt_slow.path().to_path_buf();
    let daemon_thread = thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");
        let opts = DaemonServerOptions {
            indexer: Arc::new(SlowIndexer {
                entered_tx,
                sleep_dur: Duration::from_millis(2500),
            }),
            http_router_factory: None,
            mcp_stdio_handler: None,
        };
        rt.block_on(run_worktree_daemon_with_options(&wt_path, opts))
    });

    let client = DaemonClient::for_worktree(wt_slow.path());
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    while !client.metadata_path().is_file() || !client.socket_path().exists() {
        assert!(
            Instant::now() < ready_deadline,
            "timed out waiting for in-process slow daemon to start"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let exe = ws.grafr_bin().to_path_buf();
    let wt_idx_path = wt_slow.path().to_path_buf();
    let idx_thread = thread::spawn(move || {
        let c = DaemonClient::for_worktree(&wt_idx_path);
        let _ = c.send_or_spawn(&exe, IpcRequest::IndexWorktree);
    });

    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("slow indexer must enter index_worktree");

    let stop_start = Instant::now();
    let stopped = client
        .stop_no_spawn()
        .expect("stop_no_spawn must wait cleanly for slow indexer and RocksDB close");
    let stop_elapsed = stop_start.elapsed();
    assert!(stopped, "stop_no_spawn must report running daemon stopped");
    assert!(
        stop_elapsed >= Duration::from_millis(2000),
        "stop_no_spawn must wait for in-flight indexer/store close, returned in {stop_elapsed:?}"
    );

    let daemon_res = daemon_thread.join().expect("join in-process daemon thread");
    assert!(
        daemon_res.is_ok(),
        "in-process daemon should exit cleanly: {daemon_res:?}"
    );
    let _ = idx_thread.join();

    // Immediately launch a brand-new daemon via `grafr query` right after `stop_no_spawn()` returned.
    let after_stop_ask = wt_slow
        .run_grafr(&[
            "query",
            "--json",
            "ASK { GRAPH <urn:grafr:graph:ontology> { ?s ?p ?o } }",
        ])
        .assert_success()
        .stdout_json();
    assert_eq!(after_stop_ask["boolean"], true);
}

#[test]
fn daemon_startup_failure_surfaces_actual_error_fast_instead_of_socket_timeout() {
    use std::time::{Duration, Instant};

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    repo.run_grafr(&["init"]).assert_success();
    repo.run_grafr(&["daemon", "stop"]).assert_success();

    repo.write_file(".grafr/config.toml", "[daemon\nthis is not valid toml =");

    let start = Instant::now();
    let out = repo.run_grafr(&["query", "ASK { ?s ?p ?o }"]);
    let elapsed = start.elapsed();

    out.assert_failure();
    assert!(
        elapsed < Duration::from_secs(5),
        "startup failure must fail fast instead of waiting for socket timeout (took {elapsed:?})"
    );
    assert!(
        !out.stderr
            .contains("timed out waiting for per-worktree background daemon"),
        "stderr should surface actual startup error, not socket timeout:\n{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("failed to start") && out.stderr.to_lowercase().contains("toml"),
        "stderr should include daemon StartupFailed and TOML parse detail:\n{}",
        out.stderr
    );
}

#[tokio::test]
async fn daemon_stop_closes_active_websocket_promptly() {
    use std::time::{Duration, Instant};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let ws = TestWorkspace::new().expect("create test workspace");
    let repo = ws.repo();
    repo.run_grafr(&["init"]).assert_success();

    let meta: serde_json::Value =
        serde_json::from_str(&repo.read_file(".grafr/daemon.json")).expect("parse daemon.json");
    let pid = meta["pid"].as_u64().expect("pid") as u32;
    let port = meta["port"].as_u64().expect("port") as u16;
    let token = meta["token"].as_str().expect("token");

    let ws_url = format!("ws://127.0.0.1:{port}/api/v1/events");
    let mut ws_req = ws_url.into_client_request().expect("build ws request");
    ws_req
        .headers_mut()
        .insert("Host", format!("127.0.0.1:{port}").parse().unwrap());
    ws_req.headers_mut().insert(
        "Origin",
        format!("http://127.0.0.1:{port}").parse().unwrap(),
    );
    ws_req
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());

    let (_ws_stream, upgrade_resp) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("connect authenticated WS /api/v1/events");
    assert_eq!(upgrade_resp.status().as_u16(), 101);

    let start = Instant::now();
    repo.run_grafr(&["daemon", "stop"]).assert_success();
    let elapsed = start.elapsed();

    assert!(
        elapsed < Duration::from_secs(3),
        "daemon stop must close active WebSocket promptly (took {elapsed:?})"
    );
    assert!(
        !grafr_test_support::is_grafr_process_alive(pid),
        "daemon pid={pid} must have exited after daemon stop"
    );
    assert!(!repo.grafr_dir().join("daemon.sock").exists());
    assert!(!repo.grafr_dir().join("daemon.json").exists());
}
