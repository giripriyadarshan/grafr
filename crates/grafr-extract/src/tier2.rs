use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use grafr_core::iri::{GraphKind, canonical_prefixes, code_entity_iri, gr_node};
use grafr_core::store::GrafrStore;
use oxrdf::{NamedNode, Quad};

use crate::ExtractError;
use crate::contracts::{http_contract_parts_match, parse_http_contract_key};
use crate::model::{
    ContractPolarity, EntityKind, ExtractedFile, FileKind, ResolutionConfidence, RoleSignal,
};
use crate::resolve::Pass2Output;

const DB_PACKAGES: &[&str] = &[
    // Rust
    "sqlx",
    "diesel",
    "sea-orm",
    "sea_orm",
    "tokio-postgres",
    "tokio_postgres",
    "rusqlite",
    "mongodb",
    // TypeScript / JavaScript
    "@prisma/client",
    "prisma",
    "typeorm",
    "drizzle-orm",
    "pg",
    "knex",
    "sequelize",
    "mongoose",
    "kysely",
    "better-sqlite3",
    // Python
    "sqlalchemy",
    "psycopg",
    "psycopg2",
    "psycopg2-binary",
    "asyncpg",
    "sqlmodel",
    "peewee",
    "tortoise-orm",
    "pymongo",
    // Go
    "gorm.io/gorm",
    "github.com/jackc/pgx",
    "github.com/jackc/pgx/v5",
    "github.com/jmoiron/sqlx",
    "github.com/uptrace/bun",
    "entgo.io/ent",
    // Java / Kotlin
    "org.springframework.boot:spring-boot-starter-data-jpa",
    "org.springframework.data:spring-data-jpa",
    "org.jetbrains.exposed:exposed-core",
    "org.hibernate.orm:hibernate-core",
    "org.jooq:jooq",
    // C# / .NET
    "Microsoft.EntityFrameworkCore",
    "Npgsql.EntityFrameworkCore.PostgreSQL",
    "Dapper",
    // PHP
    "doctrine/orm",
    "illuminate/database",
    // Ruby
    "activerecord",
    // C / C++
    "SQLite3",
    "sqlite3.h",
    "libpqxx",
    "pqxx/pqxx",
];

const MESSAGING_PACKAGES: &[&str] = &[
    // Rust
    "rdkafka",
    "async-nats",
    "async_nats",
    "lapin",
    "aws-sdk-sns",
    "aws-sdk-sqs",
    "aws-sdk-eventbridge",
    // TypeScript / JavaScript
    "kafkajs",
    "amqplib",
    "bullmq",
    "nats",
    "@aws-sdk/client-sns",
    "@aws-sdk/client-sqs",
    "@aws-sdk/client-eventbridge",
    // Python
    "celery",
    "kombu",
    "pika",
    "aiokafka",
    "kafka",
    "kafka-python",
    "confluent-kafka",
    "confluent_kafka",
    // Go
    "github.com/segmentio/kafka-go",
    "github.com/nats-io/nats.go",
    "github.com/confluentinc/confluent-kafka-go",
    "github.com/rabbitmq/amqp091-go",
    "github.com/IBM/sarama",
    // Java / Kotlin
    "org.springframework.kafka:spring-kafka",
    "org.springframework.amqp:spring-rabbit",
    // C# / .NET
    "MassTransit",
    "Azure.Messaging.ServiceBus",
    "RabbitMQ.Client",
    // PHP
    "symfony/messenger",
    "enqueue/rdkafka",
    // Ruby
    "sidekiq",
    "bunny",
];

const HTTP_SERVER_PACKAGES: &[&str] = &[
    // Rust
    "axum",
    "actix-web",
    "actix_web",
    "rocket",
    "warp",
    "poem",
    "salvo",
    // TypeScript / JavaScript
    "express",
    "fastify",
    "hono",
    "koa",
    "@nestjs/common",
    // Python
    "fastapi",
    "flask",
    "starlette",
    "django",
    "aiohttp",
    // Go
    "github.com/gin-gonic/gin",
    "github.com/go-chi/chi",
    "github.com/go-chi/chi/v5",
    "github.com/labstack/echo",
    "github.com/labstack/echo/v4",
    "github.com/gofiber/fiber",
    "github.com/gofiber/fiber/v2",
    "github.com/gorilla/mux",
    "google.golang.org/grpc",
    // Java / Kotlin
    "org.springframework.boot:spring-boot-starter-web",
    "io.ktor:ktor-server-core",
    "io.grpc:grpc-stub",
    // C# / .NET
    "Microsoft.AspNetCore.App",
    "Microsoft.AspNetCore.Mvc",
    // PHP
    "laravel/framework",
    "symfony/framework-bundle",
    // Ruby
    "rails",
    "sinatra",
    "actionpack",
    // C / C++
    "cpp-httplib",
    "httplib.h",
    "crow",
    "crow.h",
    "drogon",
    "drogon/drogon.h",
    "gRPC",
    "grpcpp/grpcpp.h",
];

const BUILTIN_TIER2_SPARQL_UPDATES: &[&str] = &[
    // 1. Every `gr:Endpoint` deterministically carries `gr:hasRole gr:HttpHandler`.
    r#"
    PREFIX gr: <https://grafr.dev/ontology/core#>
    INSERT {
        GRAPH <urn:grafr:graph:actual> {
            ?endpoint gr:hasRole gr:HttpHandler .
        }
    }
    WHERE {
        GRAPH <urn:grafr:graph:actual> {
            ?endpoint a gr:Endpoint .
        }
    }
    "#,
    // 2. Every Callable communicating directly with a SQL `gr:DataStore` carries `gr:hasRole gr:Repository`.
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
                    gr:communicatesVia ?ds .
            ?ds a gr:DataStore .
        }
    }
    "#,
];

/// Computes deterministic Tier-2 `ArchitecturalRole` quads prior to `BulkLoader` commit so cold
/// indexing loads both Tier-1 and core Tier-2 triples in a single batched write.
pub fn compute_tier2_role_quads(files: &[ExtractedFile], pass2: &Pass2Output) -> Vec<Quad> {
    let actual_graph = GraphKind::Actual.named_node();
    let p_has_role = gr_node("hasRole");
    let role_http = gr_node("HttpHandler");
    let role_repo = gr_node("Repository");
    let role_pub = gr_node("EventPublisher");
    let role_sub = gr_node("EventConsumer");

    let mut outbound_ext_by_entity: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for rel in &pass2.relations {
        if rel.confidence != ResolutionConfidence::Resolved {
            continue;
        }
        if let Some((pkg, sym)) = parse_external_iri(&rel.target_iri) {
            outbound_ext_by_entity
                .entry(rel.source_iri.clone())
                .or_default()
                .push((pkg, sym));
        }
    }

    let mut roles_to_emit: BTreeSet<(String, &'static str)> = BTreeSet::new();
    let mut repo_type_keys: BTreeSet<(String, String)> = BTreeSet::new();

    for file in files {
        for ent in &file.entities {
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            let exts = outbound_ext_by_entity
                .get(&ent_iri)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let uses_db_pkg = exts
                .iter()
                .any(|(pkg, _)| DB_PACKAGES.iter().any(|d| pkg.eq_ignore_ascii_case(d)));
            let uses_msg_pkg = exts.iter().any(|(pkg, _)| {
                MESSAGING_PACKAGES
                    .iter()
                    .any(|m| pkg.eq_ignore_ascii_case(m))
            });
            let uses_http_pkg = exts.iter().any(|(pkg, _)| {
                HTTP_SERVER_PACKAGES
                    .iter()
                    .any(|h| pkg.eq_ignore_ascii_case(h))
            });

            if ent.kind == EntityKind::Endpoint
                || ent.role_signals.contains(&RoleSignal::HttpEndpoint)
                || (ent.kind == EntityKind::Callable
                    && uses_http_pkg
                    && exts.iter().any(|(_, sym)| {
                        matches!(
                            sym.as_str(),
                            "HttpRequest"
                                | "HttpResponse"
                                | "IntoResponse"
                                | "Json"
                                | "Path"
                                | "Query"
                                | "State"
                        )
                    })
                    && !exts.iter().any(|(_, sym)| sym == "Router"))
            {
                roles_to_emit.insert((ent_iri.clone(), "HttpHandler"));
            }

            if uses_db_pkg
                || ent.role_signals.contains(&RoleSignal::EmbeddedSqlQuery)
                || ent.role_signals.contains(&RoleSignal::CustomRepository)
                || (ent.kind == EntityKind::TypeDefinition
                    && (ent.short_name.ends_with("Repository") || ent.short_name.ends_with("Dao")))
            {
                roles_to_emit.insert((ent_iri.clone(), "Repository"));
                if ent.kind == EntityKind::TypeDefinition {
                    repo_type_keys.insert((file.repo_rel_path.clone(), ent.qualified_name.clone()));
                }
            }

            let short_lower = ent.short_name.to_ascii_lowercase();
            let has_producer_ext = exts.iter().any(|(_, sym)| {
                let lower = sym.to_ascii_lowercase();
                lower.contains("producer") || lower.contains("publisher")
            });
            if ent.role_signals.contains(&RoleSignal::CustomEventPublisher)
                || (uses_msg_pkg
                    && (ent.role_signals.contains(&RoleSignal::MessagingPublishCall)
                        || has_producer_ext
                        || short_lower.starts_with("publish")
                        || short_lower.starts_with("emit")
                        || ent.short_name.ends_with("Publisher")
                        || ent.short_name.ends_with("Producer")))
            {
                roles_to_emit.insert((ent_iri.clone(), "EventPublisher"));
            }

            let has_consumer_ext = exts.iter().any(|(_, sym)| {
                let lower = sym.to_ascii_lowercase();
                lower.contains("consumer")
                    || lower.contains("subscriber")
                    || lower == "shared_task"
                    || lower == "task"
            });
            if ent.role_signals.contains(&RoleSignal::ConsumerDecorator)
                || ent.role_signals.contains(&RoleSignal::CustomEventConsumer)
                || (uses_msg_pkg
                    && (ent.role_signals.contains(&RoleSignal::MessagingConsumeCall)
                        || has_consumer_ext
                        || short_lower.starts_with("consume")
                        || ent.short_name.ends_with("Consumer")
                        || ent.short_name.ends_with("Subscriber")))
            {
                roles_to_emit.insert((ent_iri, "EventConsumer"));
            }
        }
    }

    for file in files {
        for ent in &file.entities {
            if matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint)
                && let Some(ref enc) = ent.enclosing_type
                && repo_type_keys.contains(&(file.repo_rel_path.clone(), enc.clone()))
            {
                let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                    .as_str()
                    .to_string();
                roles_to_emit.insert((ent_iri, "Repository"));
            }
        }
    }

    let mut quads = Vec::with_capacity(roles_to_emit.len());
    for (ent_iri, role_local) in roles_to_emit {
        let Ok(subj) = NamedNode::new(ent_iri) else {
            continue;
        };
        let role_node = match role_local {
            "HttpHandler" => role_http.clone(),
            "Repository" => role_repo.clone(),
            "EventPublisher" => role_pub.clone(),
            "EventConsumer" => role_sub.clone(),
            _ => gr_node(role_local),
        };
        quads.push(Quad::new(
            subj,
            p_has_role.clone(),
            role_node,
            actual_graph.clone(),
        ));
    }
    quads
}

#[derive(Debug, Clone)]
struct ContractParticipant {
    entity_iri: String,
    language_family: &'static str,
    is_schema: bool,
    polarity: ContractPolarity,
    http_method: Option<String>,
}

/// Materializes cross-boundary `ContractLink` (`gr:communicatesVia` AND directional predicates
/// `gr:callsEndpoint`, `gr:readsFrom`, `gr:writesTo`, `gr:publishesTo`, `gr:subscribesTo`) across
/// languages and runtimes when `CodeEntity` nodes share normalized HTTP route templates (with
/// method-aware matching), RPC/event names, or SQL table identifiers.
pub fn compute_tier2_contract_link_quads(files: &[ExtractedFile]) -> Vec<Quad> {
    let actual_graph = GraphKind::Actual.named_node();
    let p_communicates_via = gr_node("communicatesVia");
    let p_calls_endpoint = gr_node("callsEndpoint");
    let p_reads_from = gr_node("readsFrom");
    let p_writes_to = gr_node("writesTo");
    let p_publishes_to = gr_node("publishesTo");
    let p_subscribes_to = gr_node("subscribesTo");

    let mut by_group_key: BTreeMap<String, Vec<ContractParticipant>> = BTreeMap::new();
    for file in files {
        let lang_family = file.kind.language_family();
        let is_schema = matches!(file.kind, FileKind::OpenApi | FileKind::Protobuf);
        for ent in &file.entities {
            if ent.contracts.is_empty() {
                continue;
            }
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            for c in &ent.contracts {
                let (group_key, method) = if let Some((m, path)) = parse_http_contract_key(&c.key) {
                    (
                        format!("http:{path}"),
                        c.http_method.clone().or_else(|| m.map(ToOwned::to_owned)),
                    )
                } else {
                    (c.key.clone(), c.http_method.clone())
                };
                by_group_key
                    .entry(group_key)
                    .or_default()
                    .push(ContractParticipant {
                        entity_iri: ent_iri.clone(),
                        language_family: lang_family,
                        is_schema,
                        polarity: c.polarity,
                        http_method: method,
                    });
            }
        }
    }

    // `(pred_local_name, src_iri, dst_iri)`
    let mut emitted_edges: BTreeSet<(&'static str, String, String)> = BTreeSet::new();

    for (group_key, participants) in &by_group_key {
        if participants.len() < 2 {
            continue;
        }
        if group_key.starts_with("http:") {
            for a in participants {
                let is_consumer = a.polarity == ContractPolarity::Consumer;
                let is_schema_bridge = a.is_schema && a.polarity == ContractPolarity::Provider;
                if !is_consumer && !is_schema_bridge {
                    continue;
                }
                for b in participants {
                    if b.polarity == ContractPolarity::Provider
                        && a.entity_iri != b.entity_iri
                        && (!is_schema_bridge || !b.is_schema)
                        && http_contract_parts_match(
                            a.http_method.as_deref(),
                            b.http_method.as_deref(),
                        )
                    {
                        emitted_edges.insert((
                            "communicatesVia",
                            a.entity_iri.clone(),
                            b.entity_iri.clone(),
                        ));
                        emitted_edges.insert((
                            "callsEndpoint",
                            a.entity_iri.clone(),
                            b.entity_iri.clone(),
                        ));
                    }
                }
            }
        } else if group_key.starts_with("rpc:") {
            for a in participants {
                for b in participants {
                    if a.entity_iri == b.entity_iri {
                        continue;
                    }
                    match (a.polarity, b.polarity) {
                        (ContractPolarity::Consumer, ContractPolarity::Provider) => {
                            emitted_edges.insert((
                                "communicatesVia",
                                a.entity_iri.clone(),
                                b.entity_iri.clone(),
                            ));
                            emitted_edges.insert((
                                "callsEndpoint",
                                a.entity_iri.clone(),
                                b.entity_iri.clone(),
                            ));
                        }
                        (ContractPolarity::Provider, ContractPolarity::Provider)
                            if a.is_schema && !b.is_schema =>
                        {
                            emitted_edges.insert((
                                "communicatesVia",
                                a.entity_iri.clone(),
                                b.entity_iri.clone(),
                            ));
                            emitted_edges.insert((
                                "callsEndpoint",
                                a.entity_iri.clone(),
                                b.entity_iri.clone(),
                            ));
                        }
                        (
                            ContractPolarity::Producer,
                            ContractPolarity::Consumer | ContractPolarity::Provider,
                        ) => {
                            emitted_edges.insert((
                                "communicatesVia",
                                a.entity_iri.clone(),
                                b.entity_iri.clone(),
                            ));
                            emitted_edges.insert((
                                "publishesTo",
                                a.entity_iri.clone(),
                                b.entity_iri.clone(),
                            ));
                            emitted_edges.insert((
                                "subscribesTo",
                                b.entity_iri.clone(),
                                a.entity_iri.clone(),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        } else if group_key.starts_with("sql:") {
            let has_datastore_provider = participants
                .iter()
                .any(|p| p.polarity == ContractPolarity::Provider);
            let has_producer = participants
                .iter()
                .any(|p| p.polarity == ContractPolarity::Producer);

            for a in participants {
                for b in participants {
                    if a.entity_iri == b.entity_iri {
                        continue;
                    }
                    if a.polarity == ContractPolarity::Consumer
                        && b.polarity == ContractPolarity::Provider
                    {
                        emitted_edges.insert((
                            "communicatesVia",
                            a.entity_iri.clone(),
                            b.entity_iri.clone(),
                        ));
                        emitted_edges.insert((
                            "readsFrom",
                            a.entity_iri.clone(),
                            b.entity_iri.clone(),
                        ));
                    } else if a.polarity == ContractPolarity::Producer
                        && b.polarity == ContractPolarity::Provider
                    {
                        emitted_edges.insert((
                            "communicatesVia",
                            a.entity_iri.clone(),
                            b.entity_iri.clone(),
                        ));
                        emitted_edges.insert((
                            "writesTo",
                            a.entity_iri.clone(),
                            b.entity_iri.clone(),
                        ));
                    }
                    if a.polarity == ContractPolarity::Producer
                        && b.polarity == ContractPolarity::Consumer
                        && a.language_family != b.language_family
                    {
                        emitted_edges.insert((
                            "communicatesVia",
                            a.entity_iri.clone(),
                            b.entity_iri.clone(),
                        ));
                    }
                    if !has_datastore_provider
                        && !has_producer
                        && a.language_family != b.language_family
                    {
                        emitted_edges.insert((
                            "communicatesVia",
                            a.entity_iri.clone(),
                            b.entity_iri.clone(),
                        ));
                    }
                }
            }
        }
    }

    let mut quads = Vec::with_capacity(emitted_edges.len());
    for (pred_local, src, dst) in emitted_edges {
        if let (Ok(s), Ok(o)) = (NamedNode::new(src), NamedNode::new(dst)) {
            let pred = match pred_local {
                "communicatesVia" => p_communicates_via.clone(),
                "callsEndpoint" => p_calls_endpoint.clone(),
                "readsFrom" => p_reads_from.clone(),
                "writesTo" => p_writes_to.clone(),
                "publishesTo" => p_publishes_to.clone(),
                "subscribesTo" => p_subscribes_to.clone(),
                _ => gr_node(pred_local),
            };
            quads.push(Quad::new(s, pred, o, actual_graph.clone()));
        }
    }
    quads
}

/// Returns `true` when at least one `.grafr/queries/*.rq` override exists in `worktree_root`.
pub(crate) fn has_custom_sparql_queries(worktree_root: &Path) -> bool {
    let queries_dir = worktree_root.join(".grafr/queries");
    if !queries_dir.is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(&queries_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let p = entry.path();
        p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("rq")
    })
}

/// Executes any optional project-specific `.grafr/queries/*.rq` SPARQL `INSERT` overrides
/// (followed by built-in consistency rules if custom overrides added endpoints or datastore links)
/// against `urn:grafr:graph:actual`. When no custom `.rq` files exist, built-in Tier-2 roles and
/// contract links are already materialized directly into the `BulkLoader` batch.
pub fn run_tier2_sparql_materialization(
    worktree_root: &Path,
    store: &GrafrStore,
) -> Result<(), ExtractError> {
    let queries_dir = worktree_root.join(".grafr/queries");
    if !queries_dir.is_dir() {
        return Ok(());
    }

    let mut rq_files: Vec<PathBuf> = fs::read_dir(&queries_dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("rq"))
        .collect();
    rq_files.sort();
    if rq_files.is_empty() {
        return Ok(());
    }

    let prefixes = canonical_prefixes();
    let mut executed_custom = false;
    for rq_path in rq_files {
        let raw = fs::read_to_string(&rq_path)?;
        if raw.trim().is_empty() {
            continue;
        }
        let prepared = inject_missing_prefixes(&raw, &prefixes);
        store.execute_actual_materialization_update(&prepared)?;
        executed_custom = true;
    }

    if executed_custom {
        for builtin in BUILTIN_TIER2_SPARQL_UPDATES {
            store.execute_actual_materialization_update(builtin)?;
        }
    }

    Ok(())
}

fn inject_missing_prefixes(raw: &str, prefixes: &BTreeMap<String, String>) -> String {
    let lower = raw.to_ascii_lowercase();
    let mut header = String::new();
    for (prefix, iri) in prefixes {
        let needle = format!("prefix {prefix}:");
        if !lower.contains(&needle) {
            header.push_str(&format!("PREFIX {prefix}: <{iri}>\n"));
        }
    }
    if header.is_empty() {
        raw.to_string()
    } else {
        format!("{header}\n{raw}")
    }
}

fn parse_external_iri(iri: &str) -> Option<(String, String)> {
    let rest = iri.strip_prefix("urn:grafr:ext:")?;
    let (_eco, pkg_and_sym) = rest.split_once(':')?;
    let (pkg, sym) = match pkg_and_sym.split_once('#') {
        Some((p, s)) => (p, s),
        None => (pkg_and_sym, ""),
    };
    let decoded_pkg = pkg
        .replace("%40", "@")
        .replace("%2F", "/")
        .replace("%3A", ":");
    Some((decoded_pkg, sym.to_string()))
}
