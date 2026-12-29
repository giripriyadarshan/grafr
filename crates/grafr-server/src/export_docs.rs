//! Deterministic Mermaid, self-contained SVG C4 diagrams, and plain-English Markdown
//! Architecture Dossier exporters (`grafr export mermaid|svg|dossier`).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::Path;

use axum::{
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use grafr_core::iri::{domain_concept_iri, module_iri, normalize_repo_path};
use grafr_core::store::GrafrStore;
use grafr_kernel::redaction::{RedactionCandidate, is_redacted_snapshot_clean};
use serde::Deserialize;

use crate::ServerState;
use crate::export::{
    StaticPortalSnapshot, build_static_portal_snapshot_from_context, contains_worktree_host_path,
    load_snapshot_and_triples_from_store, sanitize_redacted_prose,
};
use crate::graph::{
    C4Level, EntityRecord, HierarchyLens, WorkspaceGraphSnapshot, bad_request,
    humanize_display_name, internal_error, is_excluded_test_entity, ordered_badges,
};

#[derive(Debug, Default, Deserialize)]
pub struct ExportDiagramQueryParams {
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub lens: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ExportDossierQueryParams {
    #[serde(default)]
    pub redact_source: bool,
}

pub async fn get_export_mermaid(
    State(state): State<ServerState>,
    Query(params): Query<ExportDiagramQueryParams>,
) -> Response {
    let level = match C4Level::parse(params.level.as_deref()) {
        Ok(l) => l.as_u8(),
        Err(msg) => return bad_request(&msg),
    };
    let lens = match HierarchyLens::parse(params.lens.as_deref()) {
        Ok(l) => l.as_str().to_string(),
        Err(msg) => return bad_request(&msg),
    };
    let parent = params
        .parent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let handle = state.handle.clone();
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        handle.with_store_read(true, |store| {
            export_mermaid_diagram(store, &root, level, &lens, parent.as_deref())
        })
    })
    .await;

    match res {
        Ok(Ok(mermaid)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            mermaid,
        )
            .into_response(),
        Ok(Err(msg)) => bad_request(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn get_export_svg(
    State(state): State<ServerState>,
    Query(params): Query<ExportDiagramQueryParams>,
) -> Response {
    let level = match C4Level::parse(params.level.as_deref()) {
        Ok(l) => l.as_u8(),
        Err(msg) => return bad_request(&msg),
    };
    let lens = match HierarchyLens::parse(params.lens.as_deref()) {
        Ok(l) => l.as_str().to_string(),
        Err(msg) => return bad_request(&msg),
    };
    let parent = params
        .parent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let handle = state.handle.clone();
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        handle.with_store_read(true, |store| {
            export_svg_diagram(store, &root, level, &lens, parent.as_deref())
        })
    })
    .await;

    match res {
        Ok(Ok(svg)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "image/svg+xml; charset=utf-8")],
            svg,
        )
            .into_response(),
        Ok(Err(msg)) => bad_request(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn get_export_dossier(
    State(state): State<ServerState>,
    Query(params): Query<ExportDossierQueryParams>,
) -> Response {
    let handle = state.handle.clone();
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        handle.with_store_read(true, |store| {
            export_architecture_dossier(store, &root, params.redact_source)
        })
    })
    .await;

    match res {
        Ok(Ok(md)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            md,
        )
            .into_response(),
        Ok(Err(msg)) => bad_request(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiagramNode {
    id: String,
    kind: String,
    title: String,
    subtitle: String,
    badges: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DiagramEdge {
    source: String,
    target: String,
    kind: String,
    label: String,
    dashed: bool,
}

struct DiagramSlice {
    title: String,
    nodes: Vec<DiagramNode>,
    edges: Vec<DiagramEdge>,
}

fn parse_level_u8(level: u8) -> Result<C4Level, String> {
    match level {
        1 => Ok(C4Level::Level1),
        2 => Ok(C4Level::Level2),
        3 => Ok(C4Level::Level3),
        other => Err(format!("invalid C4 level '{other}'; expected 1, 2, or 3")),
    }
}

fn build_diagram_slice(
    snap: &WorkspaceGraphSnapshot,
    level: C4Level,
    lens: HierarchyLens,
    parent_iri: Option<&str>,
) -> DiagramSlice {
    let parent = parent_iri.map(str::trim).filter(|s| !s.is_empty());
    let (mut nodes, mut edges, title) = match level {
        C4Level::Level1 => build_l1_diagram(snap, lens, parent),
        C4Level::Level2 => build_l2_diagram(snap, lens, parent),
        C4Level::Level3 => build_l3_diagram(snap, lens, parent),
    };

    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    nodes.dedup_by(|a, b| a.id == b.id);
    let node_ids: BTreeSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    edges.retain(|e| {
        e.source != e.target
            && node_ids.contains(e.source.as_str())
            && node_ids.contains(e.target.as_str())
    });
    edges.sort();
    edges.dedup();

    DiagramSlice {
        title,
        nodes,
        edges,
    }
}

fn top_level_group(repo_path: &str) -> String {
    let norm = repo_path.trim_start_matches('/');
    match norm.split_once('/') {
        Some((top, _)) if !top.is_empty() => top.to_string(),
        _ => "root".to_string(),
    }
}

fn entity_cluster_ids(
    snap: &WorkspaceGraphSnapshot,
    ent: &EntityRecord,
    lens: HierarchyLens,
) -> Vec<String> {
    match lens {
        HierarchyLens::Domain => {
            if let Some(bl) = snap.bindings_by_entity.get(&ent.iri)
                && !bl.is_empty()
            {
                return bl.iter().map(|b| b.concept_iri.clone()).collect();
            }
            if let Some(ref m_iri) = ent.enclosing_module
                && let Some(m_bl) = snap.bindings_by_entity.get(m_iri)
                && !m_bl.is_empty()
            {
                return m_bl.iter().map(|b| b.concept_iri.clone()).collect();
            }
            vec![format!(
                "urn:grafr:cluster:unmapped:{}",
                top_level_group(&ent.repo_path)
            )]
        }
        HierarchyLens::Role => {
            if !ent.roles.is_empty() {
                return ent
                    .roles
                    .iter()
                    .map(|r| format!("urn:grafr:cluster:role:{r}"))
                    .collect();
            }
            let bucket = match ent.entity_kind.as_str() {
                "Endpoint" => "HttpHandler",
                "DataStore" => "DataStore",
                "TypeDefinition" => "DomainModel",
                _ => "CoreLogic",
            };
            vec![format!("urn:grafr:cluster:role:{bucket}")]
        }
        HierarchyLens::Contract => {
            if let Some(bl) = snap.bindings_by_entity.get(&ent.iri)
                && !bl.is_empty()
            {
                return bl.iter().map(|b| b.concept_iri.clone()).collect();
            }
            vec![format!(
                "urn:grafr:cluster:boundary:{}",
                top_level_group(&ent.repo_path)
            )]
        }
    }
}

fn build_l1_diagram(
    snap: &WorkspaceGraphSnapshot,
    lens: HierarchyLens,
    parent: Option<&str>,
) -> (Vec<DiagramNode>, Vec<DiagramEdge>, String) {
    #[derive(Default)]
    struct Cluster {
        kind: String,
        label: String,
        modules: BTreeSet<String>,
        entities: BTreeSet<String>,
        badges: BTreeSet<String>,
    }

    let mut clusters: BTreeMap<String, Cluster> = BTreeMap::new();
    let mut concept_to_visible: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut keep_unmapped = true;

    if lens == HierarchyLens::Domain {
        let visible_concepts: Vec<String> = if let Some(raw_parent) = parent {
            keep_unmapped = false;
            let resolved = if snap.concepts.contains_key(raw_parent) {
                Some(raw_parent.to_string())
            } else {
                let slug = domain_concept_iri(raw_parent).as_str().to_string();
                snap.concepts.contains_key(&slug).then_some(slug)
            };
            match resolved {
                Some(p) => snap
                    .concept_children
                    .get(&p)
                    .filter(|kids| !kids.is_empty())
                    .map(|kids| kids.iter().cloned().collect())
                    .unwrap_or_else(|| vec![p]),
                None => Vec::new(),
            }
        } else {
            snap.concepts
                .iter()
                .filter(|(c_iri, rec)| {
                    !rec.broader_iris
                        .iter()
                        .any(|b| b != *c_iri && snap.concepts.contains_key(b))
                })
                .map(|(c_iri, _)| c_iri.clone())
                .collect()
        };

        for c_iri in visible_concepts {
            let Some(c) = snap.concepts.get(&c_iri) else {
                continue;
            };
            let entry = clusters.entry(c_iri.clone()).or_default();
            entry.kind = "domain_concept".to_string();
            entry.label = c.pref_label.clone();
            if let Some(cb) = snap.concept_badges.get(&c_iri) {
                entry.badges.extend(cb.iter().cloned());
            }
            if let Some(sub) = snap.concept_descendants.get(&c_iri) {
                for sc in sub {
                    concept_to_visible
                        .entry(sc.clone())
                        .or_default()
                        .insert(c_iri.clone());
                }
            }
        }
    }

    let contract_participants: BTreeSet<String> = snap
        .contract_edges
        .iter()
        .flat_map(|e| [e.source_iri.clone(), e.target_iri.clone()])
        .collect();
    let mut ent_to_clusters: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (ent_iri, ent) in &snap.entities {
        if ent.entity_kind == "Module"
            && snap
                .module_children
                .get(ent_iri)
                .is_some_and(|kids| !kids.is_empty())
        {
            continue;
        }
        if is_excluded_test_entity(snap, ent_iri, ent) {
            continue;
        }
        if lens == HierarchyLens::Contract
            && ent.contract_keys.is_empty()
            && !contract_participants.contains(ent_iri)
        {
            continue;
        }

        let raw_cids = entity_cluster_ids(snap, ent, lens);
        let cids: Vec<String> = if lens == HierarchyLens::Domain {
            let mut rolled = BTreeSet::new();
            for cid in raw_cids {
                if snap.concepts.contains_key(&cid) {
                    if let Some(targets) = concept_to_visible.get(&cid) {
                        rolled.extend(targets.iter().cloned());
                    }
                } else if keep_unmapped {
                    rolled.insert(cid);
                }
            }
            rolled.into_iter().collect()
        } else {
            raw_cids
        };
        if cids.is_empty() {
            continue;
        }
        ent_to_clusters.insert(ent_iri.clone(), cids.clone());

        for cid in cids {
            let acc = clusters.entry(cid.clone()).or_default();
            if acc.kind.is_empty() {
                if let Some(c) = snap.concepts.get(&cid) {
                    acc.kind = "domain_concept".to_string();
                    acc.label = c.pref_label.clone();
                    if let Some(cb) = snap.concept_badges.get(&cid) {
                        acc.badges.extend(cb.iter().cloned());
                    }
                } else if let Some(dir) = cid.strip_prefix("urn:grafr:cluster:unmapped:") {
                    acc.kind = "unmapped_cluster".to_string();
                    acc.label = format!("Unmapped ({dir})");
                } else if let Some(role) = cid.strip_prefix("urn:grafr:cluster:role:") {
                    acc.kind = "role_cluster".to_string();
                    acc.label = role.to_string();
                } else if let Some(b) = cid.strip_prefix("urn:grafr:cluster:boundary:") {
                    acc.kind = "contract_boundary".to_string();
                    acc.label = format!("Boundary ({b})");
                } else {
                    acc.kind = "cluster".to_string();
                    acc.label = cid.clone();
                }
            }
            acc.entities.insert(ent_iri.clone());
            if let Some(ref m) = ent.enclosing_module {
                acc.modules.insert(m.clone());
            }
            if let Some(eb) = snap.entity_badges.get(ent_iri) {
                acc.badges.extend(eb.iter().cloned());
            }
        }
    }

    let nodes: Vec<DiagramNode> = clusters
        .into_iter()
        .map(|(cid, acc)| {
            let mod_n = acc.modules.len();
            let ent_n = acc.entities.len();
            let subtitle = format!("{mod_n} modules, {ent_n} items");
            DiagramNode {
                id: cid,
                kind: acc.kind,
                title: acc.label,
                subtitle,
                badges: ordered_badges(Some(&acc.badges)),
            }
        })
        .collect();

    let mut struct_counts: BTreeMap<(String, String), (usize, bool)> = BTreeMap::new();
    if lens != HierarchyLens::Contract {
        for rel in &snap.structural_edges {
            let (Some(sc_list), Some(dc_list)) = (
                ent_to_clusters.get(&rel.source_iri),
                ent_to_clusters.get(&rel.target_iri),
            ) else {
                continue;
            };
            let is_res = !rel.confidence.eq_ignore_ascii_case("heuristic");
            for sc in sc_list {
                for dc in dc_list {
                    if sc != dc {
                        let e = struct_counts.entry((sc.clone(), dc.clone())).or_default();
                        e.0 += 1;
                        e.1 |= is_res;
                    }
                }
            }
        }
    }

    let mut contract_counts: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for ce in &snap.contract_edges {
        let (Some(sc_list), Some(dc_list)) = (
            ent_to_clusters.get(&ce.source_iri),
            ent_to_clusters.get(&ce.target_iri),
        ) else {
            continue;
        };
        for sc in sc_list {
            for dc in dc_list {
                if sc != dc {
                    contract_counts
                        .entry((sc.clone(), dc.clone()))
                        .or_default()
                        .extend(ce.contract_keys.iter().cloned());
                }
            }
        }
    }

    let mut edges = Vec::new();
    for ((src, dst), (weight, any_res)) in struct_counts {
        edges.push(DiagramEdge {
            source: src,
            target: dst,
            kind: "depends_on".to_string(),
            label: if weight == 1 {
                "uses".to_string()
            } else {
                format!("uses ({weight})")
            },
            dashed: !any_res,
        });
    }
    for ((src, dst), keys) in contract_counts {
        let label = if keys.is_empty() {
            "contract".to_string()
        } else {
            keys.into_iter().take(2).collect::<Vec<_>>().join(", ")
        };
        edges.push(DiagramEdge {
            source: src,
            target: dst,
            kind: "communicates_via".to_string(),
            label,
            dashed: false,
        });
    }

    let title = format!("C4 Level 1 - {} Lens", capitalize(lens.as_str()));
    (nodes, edges, title)
}

fn module_matches_parent(snap: &WorkspaceGraphSnapshot, mod_iri: &str, parent: &str) -> bool {
    if mod_iri == parent {
        return true;
    }
    let mut check = vec![mod_iri.to_string()];
    if let Some(kids) = snap.module_children.get(mod_iri) {
        check.extend(kids.iter().cloned());
    }
    if parent.starts_with("urn:grafr:concept:") {
        let Some(desc) = snap.concept_descendants.get(parent) else {
            return false;
        };
        return check.iter().any(|e| {
            snap.bindings_by_entity
                .get(e)
                .is_some_and(|bl| bl.iter().any(|b| desc.contains(&b.concept_iri)))
        });
    }
    if let Some(dir) = parent
        .strip_prefix("urn:grafr:cluster:unmapped:")
        .or_else(|| parent.strip_prefix("urn:grafr:cluster:boundary:"))
    {
        return snap
            .entities
            .get(mod_iri)
            .is_some_and(|m| top_level_group(&m.repo_path) == dir);
    }
    if let Some(role) = parent.strip_prefix("urn:grafr:cluster:role:") {
        return check.iter().any(|e| {
            snap.entities.get(e).is_some_and(|ent| {
                entity_cluster_ids(snap, ent, HierarchyLens::Role)
                    .iter()
                    .any(|c| c.ends_with(&format!(":{role}")))
            })
        });
    }
    let slug_concept = domain_concept_iri(parent).as_str().to_string();
    if snap.concepts.contains_key(&slug_concept) {
        return module_matches_parent(snap, mod_iri, &slug_concept);
    }
    let norm = normalize_repo_path(parent);
    snap.entities
        .get(mod_iri)
        .is_some_and(|m| m.repo_path == norm || m.repo_path.starts_with(&format!("{norm}/")))
}

fn build_l2_diagram(
    snap: &WorkspaceGraphSnapshot,
    lens: HierarchyLens,
    parent: Option<&str>,
) -> (Vec<DiagramNode>, Vec<DiagramEdge>, String) {
    let mut allowed_modules = BTreeSet::new();
    for mod_iri in &snap.modules {
        if let Some(mod_ent) = snap.entities.get(mod_iri)
            && is_excluded_test_entity(snap, mod_iri, mod_ent)
        {
            continue;
        }
        allowed_modules.insert(mod_iri.clone());
    }

    let resolve_l2 = |iri: &str| -> Option<String> {
        if let Some(ent) = snap.entities.get(iri) {
            return ent.enclosing_module.clone();
        }
        if let Some(ext) = snap.external_symbols.get(iri) {
            return Some(ext.package_iri.clone());
        }
        if snap.external_packages.contains_key(iri) {
            return Some(iri.to_string());
        }
        None
    };

    let mut struct_counts: BTreeMap<(String, String), (usize, bool)> = BTreeMap::new();
    for rel in &snap.structural_edges {
        let (Some(src), Some(dst)) = (resolve_l2(&rel.source_iri), resolve_l2(&rel.target_iri))
        else {
            continue;
        };
        if src == dst {
            continue;
        }
        if (snap.modules.contains(&src) && !allowed_modules.contains(&src))
            || (snap.modules.contains(&dst) && !allowed_modules.contains(&dst))
        {
            continue;
        }
        let is_res = !rel.confidence.eq_ignore_ascii_case("heuristic");
        let e = struct_counts.entry((src, dst)).or_default();
        e.0 += 1;
        e.1 |= is_res;
    }

    let mut contract_counts: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for ce in &snap.contract_edges {
        let (Some(src), Some(dst)) = (resolve_l2(&ce.source_iri), resolve_l2(&ce.target_iri))
        else {
            continue;
        };
        if src == dst {
            continue;
        }
        if (snap.modules.contains(&src) && !allowed_modules.contains(&src))
            || (snap.modules.contains(&dst) && !allowed_modules.contains(&dst))
        {
            continue;
        }
        contract_counts
            .entry((src, dst))
            .or_default()
            .extend(ce.contract_keys.iter().cloned());
    }

    let mut primary_scope: BTreeSet<String> = if let Some(p) = parent {
        allowed_modules
            .iter()
            .filter(|m| module_matches_parent(snap, m, p))
            .cloned()
            .collect()
    } else {
        allowed_modules.clone()
    };

    if lens == HierarchyLens::Contract {
        let contract_mods: BTreeSet<String> = contract_counts
            .keys()
            .flat_map(|(s, d)| [s.clone(), d.clone()])
            .collect();
        primary_scope.retain(|m| {
            contract_mods.contains(m)
                || snap.module_children.get(m).is_some_and(|kids| {
                    kids.iter().any(|k| {
                        snap.entities
                            .get(k)
                            .is_some_and(|e| !e.contract_keys.is_empty())
                    })
                })
        });
    }

    let mut visible = primary_scope.clone();
    if parent.is_some() {
        for (src, dst) in struct_counts.keys().chain(contract_counts.keys()) {
            if primary_scope.contains(src) {
                visible.insert(dst.clone());
            } else if primary_scope.contains(dst) {
                visible.insert(src.clone());
            }
        }
    } else if lens != HierarchyLens::Contract {
        for pkg in snap.external_packages.keys() {
            visible.insert(pkg.clone());
        }
    }

    let mut nodes = Vec::new();
    for id in &visible {
        if let Some(m) = snap.entities.get(id) {
            let count = snap.module_children.get(id).map_or(0, BTreeSet::len);
            nodes.push(DiagramNode {
                id: id.clone(),
                kind: "module".to_string(),
                title: humanize_display_name(
                    "module",
                    Some("Module"),
                    &m.repo_path,
                    Some(&m.repo_path),
                ),
                subtitle: format!("{} ({count} symbols)", m.repo_path),
                badges: ordered_badges(snap.module_badges.get(id)),
            });
        } else if let Some((eco, pkg, sym_count)) = snap.external_packages.get(id) {
            nodes.push(DiagramNode {
                id: id.clone(),
                kind: "external_package".to_string(),
                title: format!("{eco}:{pkg}"),
                subtitle: format!("external ({sym_count} symbols)"),
                badges: Vec::new(),
            });
        }
    }

    let mut edges = Vec::new();
    if lens != HierarchyLens::Contract {
        for ((src, dst), (w, any_res)) in struct_counts {
            if visible.contains(&src) && visible.contains(&dst) {
                edges.push(DiagramEdge {
                    source: src,
                    target: dst,
                    kind: "depends_on".to_string(),
                    label: if w == 1 {
                        "depends on".to_string()
                    } else {
                        format!("depends on ({w})")
                    },
                    dashed: !any_res,
                });
            }
        }
    }
    for ((src, dst), keys) in contract_counts {
        if visible.contains(&src) && visible.contains(&dst) {
            let label = if keys.is_empty() {
                "contract".to_string()
            } else {
                keys.into_iter().take(2).collect::<Vec<_>>().join(", ")
            };
            edges.push(DiagramEdge {
                source: src,
                target: dst,
                kind: "communicates_via".to_string(),
                label,
                dashed: false,
            });
        }
    }

    let title = format!("C4 Level 2 - {} Lens", capitalize(lens.as_str()));
    (nodes, edges, title)
}

fn build_l3_diagram(
    snap: &WorkspaceGraphSnapshot,
    lens: HierarchyLens,
    parent: Option<&str>,
) -> (Vec<DiagramNode>, Vec<DiagramEdge>, String) {
    let resolved_mod = parent.and_then(|p| {
        if snap.modules.contains(p) {
            Some(p.to_string())
        } else {
            let cand = module_iri(p).as_str().to_string();
            snap.modules.contains(&cand).then_some(cand)
        }
    });

    let mut seeds = BTreeSet::new();
    if let Some(ref mod_iri) = resolved_mod {
        if let Some(kids) = snap.module_children.get(mod_iri) {
            for k in kids {
                if snap
                    .entities
                    .get(k)
                    .is_some_and(|e| !is_excluded_test_entity(snap, k, e))
                {
                    seeds.insert(k.clone());
                }
            }
        }
    } else {
        for (iri, ent) in &snap.entities {
            if ent.entity_kind == "Module" || is_excluded_test_entity(snap, iri, ent) {
                continue;
            }
            if lens == HierarchyLens::Contract && ent.contract_keys.is_empty() {
                continue;
            }
            seeds.insert(iri.clone());
        }
    }

    let mut visible = seeds.clone();
    if resolved_mod.is_some() {
        for seed in &seeds {
            if let Some(idxs) = snap.outbound_struct_adj.get(seed) {
                for &i in idxs {
                    let rel = &snap.structural_edges[i];
                    if !snap.modules.contains(&rel.target_iri) {
                        visible.insert(rel.target_iri.clone());
                    }
                }
            }
            if let Some(idxs) = snap.inbound_struct_adj.get(seed) {
                for &i in idxs {
                    let rel = &snap.structural_edges[i];
                    if !snap.modules.contains(&rel.source_iri) {
                        visible.insert(rel.source_iri.clone());
                    }
                }
            }
            if let Some(idxs) = snap.outbound_contract_adj.get(seed) {
                for &i in idxs {
                    visible.insert(snap.contract_edges[i].target_iri.clone());
                }
            }
            if let Some(idxs) = snap.inbound_contract_adj.get(seed) {
                for &i in idxs {
                    visible.insert(snap.contract_edges[i].source_iri.clone());
                }
            }
        }
    }

    let mut nodes = Vec::new();
    for id in &visible {
        if let Some(ent) = snap.entities.get(id) {
            if ent.entity_kind == "Module" {
                continue;
            }
            let kind_slug = match ent.entity_kind.as_str() {
                "Endpoint" => "endpoint",
                "TypeDefinition" => "type_definition",
                "DataStore" => "data_store",
                "Callable" => "callable",
                _ => "code_entity",
            };
            nodes.push(DiagramNode {
                id: id.clone(),
                kind: kind_slug.to_string(),
                title: humanize_display_name(
                    kind_slug,
                    Some(&ent.entity_kind),
                    &ent.qualified_name,
                    Some(&ent.repo_path),
                ),
                subtitle: format!("{} ({})", ent.entity_kind, ent.repo_path),
                badges: ordered_badges(snap.entity_badges.get(id)),
            });
        } else if let Some(ext) = snap.external_symbols.get(id) {
            let label = match &ext.qualified_name {
                Some(sym) => format!("{}:{}#{sym}", ext.ecosystem, ext.package_name),
                None => format!("{}:{}", ext.ecosystem, ext.package_name),
            };
            nodes.push(DiagramNode {
                id: id.clone(),
                kind: "external_symbol".to_string(),
                title: label,
                subtitle: format!("external ({})", ext.ecosystem),
                badges: Vec::new(),
            });
        }
    }

    let mut edges = Vec::new();
    if lens != HierarchyLens::Contract {
        for rel in &snap.structural_edges {
            if visible.contains(&rel.source_iri) && visible.contains(&rel.target_iri) {
                edges.push(DiagramEdge {
                    source: rel.source_iri.clone(),
                    target: rel.target_iri.clone(),
                    kind: rel.kind.clone(),
                    label: rel.kind.clone(),
                    dashed: rel.confidence.eq_ignore_ascii_case("heuristic"),
                });
            }
        }
    }
    for ce in &snap.contract_edges {
        if visible.contains(&ce.source_iri) && visible.contains(&ce.target_iri) {
            let label = if ce.contract_keys.is_empty() {
                "communicatesVia".to_string()
            } else {
                ce.contract_keys
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            edges.push(DiagramEdge {
                source: ce.source_iri.clone(),
                target: ce.target_iri.clone(),
                kind: "communicates_via".to_string(),
                label,
                dashed: false,
            });
        }
    }

    let title = format!("C4 Level 3 - {} Lens", capitalize(lens.as_str()));
    (nodes, edges, title)
}

/// Emits a deterministic, canonically sorted Mermaid `flowchart TD` C4 diagram
/// matching the Level 1/2/3 slice (`domain`, `role`, `contract`).
pub fn export_mermaid_diagram(
    store: &GrafrStore,
    worktree_root: &Path,
    level: u8,
    lens: &str,
    parent_iri: Option<&str>,
) -> Result<String, String> {
    let c4_level = parse_level_u8(level)?;
    let parsed_lens = HierarchyLens::parse(Some(lens))?;
    let ctx = load_snapshot_and_triples_from_store(store, worktree_root, false)?;
    let slice = build_diagram_slice(&ctx.snap, c4_level, parsed_lens, parent_iri);

    let mut out = String::new();
    out.push_str("flowchart TD\n");

    if slice.nodes.is_empty() {
        out.push_str("    empty[\"No architectural nodes in this slice\"]\n");
        return Ok(out);
    }

    let mut id_map: HashMap<&str, String> = HashMap::with_capacity(slice.nodes.len());
    for (idx, node) in slice.nodes.iter().enumerate() {
        let short_id = format!("n{idx}");
        let safe_title = sanitize_mermaid_text(&node.title);
        let safe_sub = sanitize_mermaid_text(&node.subtitle);
        let badge_suffix = if node.badges.is_empty() {
            String::new()
        } else {
            format!(" | {}", sanitize_mermaid_text(&node.badges.join(", ")))
        };
        let label = format!("{safe_title}\\n[{safe_sub}{badge_suffix}]");
        let _ = writeln!(out, "    {short_id}[\"{label}\"]");
        id_map.insert(node.id.as_str(), short_id);
    }

    for edge in &slice.edges {
        let (Some(src), Some(dst)) = (
            id_map.get(edge.source.as_str()),
            id_map.get(edge.target.as_str()),
        ) else {
            continue;
        };
        let safe_label = sanitize_mermaid_text(&edge.label);
        let arrow = if edge.dashed { "-.->" } else { "-->" };
        if safe_label.is_empty() {
            let _ = writeln!(out, "    {src} {arrow} {dst}");
        } else {
            let _ = writeln!(out, "    {src} {arrow}|\"{safe_label}\"| {dst}");
        }
    }

    Ok(out)
}

fn sanitize_mermaid_text(raw: &str) -> String {
    let mut no_tags = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => no_tags.push(ch),
            _ => {}
        }
    }
    no_tags
        .replace('"', "'")
        .replace(['\r', '\n', '\t'], " ")
        .replace('|', "/")
        .trim()
        .to_string()
}

/// Emits a deterministic, self-contained `<svg ...>` C4 diagram with layered topological
/// layout, readable cards, health/role badges, directional edges, and zero external URLs.
pub fn export_svg_diagram(
    store: &GrafrStore,
    worktree_root: &Path,
    level: u8,
    lens: &str,
    parent_iri: Option<&str>,
) -> Result<String, String> {
    let c4_level = parse_level_u8(level)?;
    let parsed_lens = HierarchyLens::parse(Some(lens))?;
    let ctx = load_snapshot_and_triples_from_store(store, worktree_root, false)?;
    let slice = build_diagram_slice(&ctx.snap, c4_level, parsed_lens, parent_iri);

    const CARD_W: usize = 236;
    const CARD_H: usize = 84;
    const H_GAP: usize = 40;
    const V_GAP: usize = 68;
    const PAD_X: usize = 36;
    const HEADER_H: usize = 56;
    const MAX_PER_ROW: usize = 4;

    if slice.nodes.is_empty() {
        let w = 480;
        let h = 180;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w} {h}\" width=\"{w}\" height=\"{h}\" role=\"img\" aria-label=\"{}\">",
            escape_xml(&slice.title)
        );
        out.push_str("<rect width=\"100%\" height=\"100%\" fill=\"#f8fafc\"/>");
        let _ = writeln!(
            out,
            "<text x=\"240\" y=\"96\" text-anchor=\"middle\" font-family=\"-apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif\" font-size=\"14\" fill=\"#475569\">No architectural nodes in this view</text>"
        );
        out.push_str("</svg>\n");
        return Ok(out);
    }

    // Assign deterministic topological layers (cycle-safe)
    let mut adj: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut indeg: BTreeMap<&str, usize> = BTreeMap::new();
    for n in &slice.nodes {
        indeg.insert(n.id.as_str(), 0);
        adj.insert(n.id.as_str(), BTreeSet::new());
    }
    for e in &slice.edges {
        if adj
            .get_mut(e.source.as_str())
            .is_some_and(|s| s.insert(e.target.as_str()))
            && let Some(cnt) = indeg.get_mut(e.target.as_str())
        {
            *cnt += 1;
        }
    }

    let mut layer_of: BTreeMap<&str, usize> = BTreeMap::new();
    let mut queue: VecDeque<&str> = indeg
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(id, _)| *id)
        .collect();
    for id in &queue {
        layer_of.insert(*id, 0);
    }

    while let Some(curr) = queue.pop_front() {
        let curr_l = layer_of.get(curr).copied().unwrap_or(0);
        if let Some(nbrs) = adj.get(curr) {
            for &next in nbrs {
                let candidate = curr_l + 1;
                let entry = layer_of.entry(next).or_insert(0);
                if candidate > *entry {
                    *entry = candidate;
                }
                if let Some(d) = indeg.get_mut(next) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        queue.push_back(next);
                    }
                }
            }
        }
    }

    // Assign any remaining cycle nodes deterministically
    let fallback_layer = layer_of.values().copied().max().unwrap_or(0);
    for n in &slice.nodes {
        layer_of.entry(n.id.as_str()).or_insert(fallback_layer);
    }

    let mut rows: Vec<Vec<&DiagramNode>> = Vec::new();
    let max_layer = layer_of.values().copied().max().unwrap_or(0);
    for l in 0..=max_layer {
        let mut layer_nodes: Vec<&DiagramNode> = slice
            .nodes
            .iter()
            .filter(|n| layer_of.get(n.id.as_str()).copied() == Some(l))
            .collect();
        layer_nodes.sort_by(|a, b| a.id.cmp(&b.id));
        for chunk in layer_nodes.chunks(MAX_PER_ROW) {
            rows.push(chunk.to_vec());
        }
    }

    let max_cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let content_w = max_cols * CARD_W + max_cols.saturating_sub(1) * H_GAP;
    let width = (content_w + 2 * PAD_X).max(520);
    let height = HEADER_H + rows.len() * CARD_H + rows.len().saturating_sub(1) * V_GAP + PAD_X;

    let mut coords: HashMap<&str, (usize, usize)> = HashMap::new();
    for (r_idx, row) in rows.iter().enumerate() {
        let row_w = row.len() * CARD_W + row.len().saturating_sub(1) * H_GAP;
        let start_x = (width - row_w) / 2;
        let y = HEADER_H + r_idx * (CARD_H + V_GAP);
        for (c_idx, node) in row.iter().enumerate() {
            let x = start_x + c_idx * (CARD_W + H_GAP);
            coords.insert(node.id.as_str(), (x, y));
        }
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" width=\"{width}\" height=\"{height}\" role=\"img\" aria-label=\"{}\">",
        escape_xml(&slice.title)
    );
    out.push_str("<defs>\n");
    out.push_str("  <marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"7\" markerHeight=\"7\" orient=\"auto-start-reverse\">\n");
    out.push_str("    <path d=\"M 0 1 L 10 5 L 0 9 z\" fill=\"#64748b\"/>\n");
    out.push_str("  </marker>\n");
    out.push_str("</defs>\n");
    out.push_str("<style>\n");
    out.push_str(
        "  text { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif; }\n",
    );
    out.push_str("</style>\n");
    let _ = writeln!(
        out,
        "<rect width=\"{width}\" height=\"{height}\" fill=\"#f8fafc\"/>"
    );
    let _ = writeln!(
        out,
        "<text x=\"{PAD_X}\" y=\"32\" font-size=\"16\" font-weight=\"700\" fill=\"#0f172a\">{}</text>",
        escape_xml(&slice.title)
    );

    // Edges first (underneath cards)
    for edge in &slice.edges {
        let (Some(&(sx, sy)), Some(&(tx, ty))) = (
            coords.get(edge.source.as_str()),
            coords.get(edge.target.as_str()),
        ) else {
            continue;
        };
        let x1 = sx + CARD_W / 2;
        let y1 = if sy <= ty { sy + CARD_H } else { sy };
        let x2 = tx + CARD_W / 2;
        let y2 = if sy <= ty { ty } else { ty + CARD_H };
        let mid_y = (y1 + y2) / 2;
        let stroke = if edge.kind == "communicates_via" {
            "#0284c7"
        } else {
            "#64748b"
        };
        let dash = if edge.dashed {
            " stroke-dasharray=\"5,4\""
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "<path d=\"M {x1} {y1} C {x1} {mid_y}, {x2} {mid_y}, {x2} {y2}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"1.6\"{dash} marker-end=\"url(#arrow)\"/>"
        );
        if !edge.label.is_empty() {
            let lx = (x1 + x2) / 2;
            let ly = mid_y.saturating_sub(4);
            let short_lbl = truncate_text(&edge.label, 24);
            let _ = writeln!(
                out,
                "<text x=\"{lx}\" y=\"{ly}\" text-anchor=\"middle\" font-size=\"10\" fill=\"#475569\">{}</text>",
                escape_xml(&short_lbl)
            );
        }
    }

    // Node cards
    for node in &slice.nodes {
        let Some(&(x, y)) = coords.get(node.id.as_str()) else {
            continue;
        };
        let accent = match node.kind.as_str() {
            "domain_concept" => "#2563eb",
            "module" => "#0f766e",
            "endpoint" => "#7c3aed",
            "data_store" => "#d97706",
            "external_package" | "external_symbol" => "#64748b",
            _ => "#334155",
        };
        let border = if node.badges.iter().any(|b| b == "gate_failed") {
            "#dc2626"
        } else {
            "#cbd5e1"
        };
        let _ = writeln!(out, "<g transform=\"translate({x},{y})\">");
        let _ = writeln!(
            out,
            "  <rect width=\"{CARD_W}\" height=\"{CARD_H}\" rx=\"10\" fill=\"#ffffff\" stroke=\"{border}\" stroke-width=\"1.5\"/>"
        );
        let _ = writeln!(
            out,
            "  <rect width=\"6\" height=\"{CARD_H}\" rx=\"3\" fill=\"{accent}\"/>"
        );
        let title_str = truncate_text(&node.title, 26);
        let sub_str = truncate_text(&node.subtitle, 32);
        let _ = writeln!(
            out,
            "  <text x=\"16\" y=\"26\" font-size=\"13\" font-weight=\"600\" fill=\"#0f172a\">{}</text>",
            escape_xml(&title_str)
        );
        let _ = writeln!(
            out,
            "  <text x=\"16\" y=\"46\" font-size=\"11\" fill=\"#475569\">{}</text>",
            escape_xml(&sub_str)
        );
        let badge_text = if node.badges.is_empty() {
            node.kind.replace('_', " ")
        } else {
            node.badges.join(" · ")
        };
        let _ = writeln!(
            out,
            "  <text x=\"16\" y=\"68\" font-size=\"10\" font-weight=\"500\" fill=\"{accent}\">{}</text>",
            escape_xml(&truncate_text(&badge_text, 34))
        );
        out.push_str("</g>\n");
    }

    out.push_str("</svg>\n");
    Ok(out)
}

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn truncate_text(raw: &str, max_chars: usize) -> String {
    let count = raw.chars().count();
    if count <= max_chars {
        raw.to_string()
    } else {
        let mut s: String = raw.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn capitalize(s: &str) -> String {
    let mut ch = s.chars();
    match ch.next() {
        Some(f) => format!("{}{}", f.to_uppercase(), ch.as_str()),
        None => String::new(),
    }
}

/// Generates a comprehensive plain-English Markdown Architecture Dossier containing
/// Executive Overview, Business Capabilities Catalog, Data Access Matrix, Vendor Footprint,
/// Standing Guardrails, and an embedded Mermaid C4 System Context diagram.
pub fn export_architecture_dossier(
    store: &GrafrStore,
    worktree_root: &Path,
    redact_source: bool,
) -> Result<String, String> {
    let ctx = load_snapshot_and_triples_from_store(store, worktree_root, false)?;
    let snapshot =
        build_static_portal_snapshot_from_context(&ctx, worktree_root, redact_source, false)?;
    let mermaid = export_mermaid_diagram(store, worktree_root, 1, "domain", None)?;
    let mut md = render_dossier_markdown(&snapshot, &mermaid);

    if redact_source {
        md = sanitize_redacted_prose(&md, worktree_root);
        let samples = [md.as_str()];
        let candidate = RedactionCandidate {
            has_source_snippets: !snapshot.source_snippets.is_empty(),
            has_abs_host_paths: contains_worktree_host_path(&md, worktree_root),
            has_daemon_tokens: false,
            raw_text_samples: &samples,
        };
        if !is_redacted_snapshot_clean(&candidate) {
            return Err(
                "redacted architecture dossier rejected by grafr_kernel::redaction policy"
                    .to_string(),
            );
        }
    }

    Ok(md)
}

fn render_dossier_markdown(snapshot: &StaticPortalSnapshot, mermaid: &str) -> String {
    let es = &snapshot.executive_summary;
    let mut out = String::new();

    let _ = writeln!(out, "# Architecture Dossier: {}\n", snapshot.repo_name);
    let _ = writeln!(out, "- **Commit:** `{}`", snapshot.commit_sha);
    let _ = writeln!(out, "- **Generated:** `{}`", snapshot.generated_at);
    let _ = writeln!(
        out,
        "- **Source Redaction:** {}\n",
        if snapshot.redacted {
            "Enabled (executive privacy mode — zero raw source code)"
        } else {
            "Disabled"
        }
    );

    // Executive Overview & System Health table
    out.push_str("## Executive Overview & System Health\n\n");
    out.push_str("| Metric | Value |\n");
    out.push_str("| :--- | :--- |\n");
    let _ = writeln!(out, "| Business Capabilities | {} |", es.total_capabilities);
    let _ = writeln!(out, "| Components / Modules | {} |", es.total_modules);
    let _ = writeln!(out, "| Code Entities (non-test) | {} |", es.total_entities);
    let _ = writeln!(out, "| API Endpoints | {} |", es.total_endpoints);
    let _ = writeln!(out, "| Data Stores | {} |", es.total_datastores);
    let _ = writeln!(
        out,
        "| Curation Coverage | {} curated, {} inferred, {} unmapped |",
        es.curation_coverage.curated, es.curation_coverage.inferred, es.curation_coverage.unmapped
    );
    let _ = writeln!(
        out,
        "| Test Traceability (Endpoints) | {}/{} ({}%) |",
        es.test_traceability.endpoints_with_tests,
        es.test_traceability.total_endpoints,
        es.test_traceability.coverage_percentage
    );
    let _ = writeln!(
        out,
        "| Edge Confidence | {}% Resolved ({} resolved, {} heuristic) |",
        es.edge_confidence.resolved_percentage,
        es.edge_confidence.resolved_edges_in_slice,
        es.edge_confidence.heuristic_edges_in_slice
    );
    let _ = writeln!(
        out,
        "| Standing Guardrails | {} rule(s), {} active violation(s) |",
        es.guardrail_count, es.shacl_violation_count
    );
    if !es.language_breakdown.is_empty() {
        let langs: Vec<String> = es
            .language_breakdown
            .iter()
            .map(|(k, v)| format!("{k} ({v})"))
            .collect();
        let _ = writeln!(out, "| Languages | {} |", langs.join(", "));
    }
    out.push('\n');

    // Embedded Mermaid C4 System Context diagram
    out.push_str("## System Context Diagram (C4 Level 1)\n\n");
    out.push_str("```mermaid\n");
    out.push_str(mermaid.trim_end());
    out.push_str("\n```\n\n");

    // Business Capabilities Catalog (hierarchical)
    out.push_str("## Business Capabilities Catalog\n\n");
    if snapshot.concepts.is_empty() {
        out.push_str("No curated or inferred Business Capabilities recorded yet.\n\n");
    } else {
        let concept_by_iri: HashMap<&str, _> = snapshot
            .concepts
            .iter()
            .map(|c| (c.iri.as_str(), c))
            .collect();
        let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut roots = Vec::new();
        for c in &snapshot.concepts {
            let parent = c
                .broader_iris
                .iter()
                .find(|b| *b != &c.iri && concept_by_iri.contains_key(b.as_str()));
            match parent {
                Some(p) => children.entry(p.as_str()).or_default().push(c.iri.as_str()),
                None => roots.push(c.iri.as_str()),
            }
        }
        roots.sort();

        let mut mod_by_concept: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for m in &snapshot.modules {
            for c_iri in &m.domain_concepts {
                mod_by_concept
                    .entry(c_iri.as_str())
                    .or_default()
                    .insert(m.repo_path.as_str());
            }
        }
        let mut endpoints_by_concept: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for e in &snapshot.entities {
            if e.entity_kind == "Endpoint" {
                for c_iri in &e.domain_concepts {
                    endpoints_by_concept
                        .entry(c_iri.as_str())
                        .or_default()
                        .push(format!("{} (`{}`)", e.display_name, e.repo_path));
                }
            }
        }

        let mut visited = BTreeSet::new();
        for root in roots {
            render_capability_tree(
                root,
                0,
                &concept_by_iri,
                &children,
                &mod_by_concept,
                &endpoints_by_concept,
                &mut visited,
                &mut out,
            );
        }
    }

    // Data Ownership & Access Matrix
    out.push_str("## Data Ownership & Access Matrix\n\n");
    if snapshot.data_access_matrix.is_empty() {
        out.push_str("No DataStore entities or data-access contracts detected.\n\n");
    } else {
        out.push_str("| Data Store | Readers (by Capability) | Writers (by Capability) | Shared Multi-Writer Risk |\n");
        out.push_str("| :--- | :--- | :--- | :--- |\n");
        for entry in &snapshot.data_access_matrix {
            let readers = if entry.readers.is_empty() {
                "None".to_string()
            } else {
                entry
                    .readers
                    .iter()
                    .map(|r| format!("{} (`{}`)", r.capability_label, r.repo_path))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            let writers = if entry.writers.is_empty() {
                "None".to_string()
            } else {
                entry
                    .writers
                    .iter()
                    .map(|w| format!("{} (`{}`)", w.capability_label, w.repo_path))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            let risk = if entry.multi_writer {
                "Yes (multiple writers)"
            } else {
                "No"
            };
            let _ = writeln!(
                out,
                "| **{}** (`{}`) | {} | {} | {} |",
                entry.data_store_name.replace('|', "\\|"),
                entry.repo_path,
                readers.replace('|', "\\|"),
                writers.replace('|', "\\|"),
                risk
            );
        }
        out.push('\n');
    }

    // External Integrations & Vendor Footprint
    out.push_str("## External Integrations & Vendor Footprint\n\n");
    if snapshot.vendor_footprint.is_empty() {
        out.push_str("No external package or vendor dependencies recorded.\n\n");
    } else {
        out.push_str(
            "| Package | Ecosystem | Capabilities Using | Modules | Referenced Symbols |\n",
        );
        out.push_str("| :--- | :--- | :--- | :--- | ---: |\n");
        for v in &snapshot.vendor_footprint {
            let caps = if v.capabilities.is_empty() {
                "Unmapped".to_string()
            } else {
                v.capabilities.join(", ")
            };
            let mods = if v.modules.is_empty() {
                "-".to_string()
            } else {
                v.modules
                    .iter()
                    .map(|m| format!("`{m}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} |",
                v.package_key.replace('|', "\\|"),
                v.ecosystem,
                caps.replace('|', "\\|"),
                mods.replace('|', "\\|"),
                v.symbol_count
            );
        }
        out.push('\n');
    }

    // Standing Architectural Guardrails
    out.push_str("## Standing Architectural Guardrails\n\n");
    if snapshot.guardrails.is_empty() {
        out.push_str("No custom SHACL architectural guardrails installed in `.grafr/shapes/`.\n\n");
    } else {
        for g in &snapshot.guardrails {
            let status = if g.violation_count == 0 {
                "Passing"
            } else {
                "Violated"
            };
            let _ = writeln!(
                out,
                "- **{}** (`{}` — {}): {}",
                g.title, g.relative_file, status, g.description
            );
        }
        out.push('\n');
    }

    if let Some(ref brief) = snapshot.active_plan_brief {
        out.push_str("## Active Change Plan\n\n");
        let _ = writeln!(out, "{}\n", brief.scope_summary);
    }

    out.trim_end().to_string() + "\n"
}

#[allow(clippy::too_many_arguments)]
fn render_capability_tree<'a>(
    c_iri: &'a str,
    depth: usize,
    concept_by_iri: &HashMap<&'a str, &'a crate::export::PortalConcept>,
    children: &BTreeMap<&'a str, Vec<&'a str>>,
    mod_by_concept: &BTreeMap<&'a str, BTreeSet<&'a str>>,
    endpoints_by_concept: &BTreeMap<&'a str, Vec<String>>,
    visited: &mut BTreeSet<&'a str>,
    out: &mut String,
) {
    if !visited.insert(c_iri) {
        return;
    }
    let Some(c) = concept_by_iri.get(c_iri) else {
        return;
    };
    let indent = "  ".repeat(depth);
    let summary = c
        .definition
        .as_deref()
        .or(c.summary.as_deref())
        .unwrap_or("Business capability.");
    let _ = writeln!(
        out,
        "{indent}- **{}** (`{}` · {} modules · {} entities · {} linked tests): {}",
        c.pref_label,
        c.curation_state,
        c.member_module_count,
        c.member_entity_count,
        c.linked_test_count,
        summary
    );
    if let Some(mods) = mod_by_concept.get(c_iri)
        && !mods.is_empty()
    {
        let mod_list: Vec<String> = mods.iter().map(|m| format!("`{m}`")).collect();
        let _ = writeln!(out, "{indent}  - Components: {}", mod_list.join(", "));
    }
    if let Some(eps) = endpoints_by_concept.get(c_iri)
        && !eps.is_empty()
    {
        let _ = writeln!(out, "{indent}  - Endpoints: {}", eps.join(", "));
    }

    if let Some(kids) = children.get(c_iri) {
        let mut sorted = kids.clone();
        sorted.sort();
        for kid in sorted {
            render_capability_tree(
                kid,
                depth + 1,
                concept_by_iri,
                children,
                mod_by_concept,
                endpoints_by_concept,
                visited,
                out,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_mermaid_text_strips_html_tags_and_quotes() {
        let cleaned = sanitize_mermaid_text("Order<br/>\"Service\" | v1\nline2");
        assert!(!cleaned.contains('<'));
        assert!(!cleaned.contains('>'));
        assert!(!cleaned.contains('"'));
        assert!(!cleaned.contains('\n'));
    }

    #[test]
    fn escape_xml_escapes_all_reserved_characters() {
        assert_eq!(
            escape_xml("a & b <c> \"d\" 'e'"),
            "a &amp; b &lt;c&gt; &quot;d&quot; &apos;e&apos;"
        );
    }
}
