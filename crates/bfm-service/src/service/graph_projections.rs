//! Projection definitions per graph: which part of the graph an algorithm
//! runs on. Changing one needs `ontology-admin`; reading one, or resolving it
//! to a subgraph, needs `read`.

use bfm_core::access::{Need, OntologyAdmin, Permit, Read};
use bfm_core::graph_projection::{ProjectionDefinition, Subgraph, name_is_valid};
use bfm_store::port::{StorageLike, StoredProjection};
use serde_json::Value;

use super::MemoryService;
use crate::fault::{Fault, ServiceCode};

/// A projection resolved at one graph revision.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedProjection {
    pub projection: StoredProjection,
    pub revision: i64,
    pub subgraph: Subgraph,
}

fn checked_name(name: &str) -> Result<&str, Fault> {
    if name_is_valid(name) {
        Ok(name)
    } else {
        Err(Fault::bad_request(format!(
            "invalid projection name {name:?}: use 1 to 64 lowercase letters, digits, '_' or '-'"
        )))
    }
}

fn not_found(name: &str) -> Fault {
    Fault::not_found(format!("projection {name} does not exist"))
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub(super) fn check_graph<N: Need>(&self, permit: Permit<'_, N>) -> Result<(), Fault> {
        if permit.graph() != self.graph() {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                format!(
                    "permit is for graph {}, not {}",
                    permit.graph(),
                    self.graph()
                ),
            ));
        }
        Ok(())
    }

    /// Stores `definition` as the next version of projection `name`. Sending
    /// the live definition again changes nothing. Answers the live version and
    /// whether a version was written.
    ///
    /// # Errors
    ///
    /// A 400 for a bad name or a definition that does not parse; a 403 when the
    /// permit is for another graph.
    pub async fn put_projection(
        &self,
        admin: Permit<'_, OntologyAdmin>,
        name: &str,
        definition: &Value,
    ) -> Result<(StoredProjection, bool), Fault> {
        self.check_graph(admin)?;
        let name = checked_name(name)?;
        let parsed = ProjectionDefinition::parse(definition).map_err(Fault::bad_request)?;
        let actor = admin.actor().origin().principal;
        Ok(self
            .storage()
            .put_projection(name, &parsed.to_value(), &actor)
            .await?)
    }

    /// Retires projection `name`; its versions stay readable by number.
    ///
    /// # Errors
    ///
    /// A 400 for a bad name; a 403 when the permit is for another graph.
    pub async fn delete_projection(
        &self,
        admin: Permit<'_, OntologyAdmin>,
        name: &str,
    ) -> Result<bool, Fault> {
        self.check_graph(admin)?;
        let name = checked_name(name)?;
        let actor = admin.actor().origin().principal;
        Ok(self.storage().delete_projection(name, &actor).await?)
    }

    /// The live version of projection `name`, or `version` of it.
    ///
    /// # Errors
    ///
    /// A 400 for a bad name or non-positive version; a 403 when the permit is
    /// for another graph; a 404 when no matching projection exists.
    pub async fn get_projection(
        &self,
        read: Permit<'_, Read>,
        name: &str,
        version: Option<i64>,
    ) -> Result<StoredProjection, Fault> {
        self.check_graph(read)?;
        let name = checked_name(name)?;
        if let Some(v) = version
            && v < 1
        {
            return Err(Fault::bad_request(format!(
                "projection version must be at least 1, got {v}"
            )));
        }
        self.storage()
            .get_projection(name, version)
            .await?
            .ok_or_else(|| not_found(name))
    }

    /// The live version of every projection of the graph.
    ///
    /// # Errors
    ///
    /// A 403 when the permit is for another graph.
    pub async fn list_projections(
        &self,
        read: Permit<'_, Read>,
    ) -> Result<Vec<StoredProjection>, Fault> {
        self.check_graph(read)?;
        Ok(self.storage().list_projections().await?)
    }

    /// Every version of projection `name`, oldest first.
    ///
    /// # Errors
    ///
    /// A 400 for a bad name; a 403 when the permit is for another graph; a 404
    /// when `name` has no history.
    pub async fn projection_history(
        &self,
        read: Permit<'_, Read>,
        name: &str,
    ) -> Result<Vec<StoredProjection>, Fault> {
        self.check_graph(read)?;
        let name = checked_name(name)?;
        let history = self.storage().projection_history(name).await?;
        if history.is_empty() {
            return Err(not_found(name));
        }
        Ok(history)
    }

    /// The subgraph projection `name` selects at graph `revision`, or at the
    /// current revision when `None`. The answer names the revision and the
    /// projection version it used; the same pair always yields the same
    /// subgraph.
    ///
    /// # Errors
    ///
    /// A 403 when the permit is for another graph, a 404 for an unknown or
    /// retired projection/version, a 400 for a negative revision or one the
    /// graph has not reached.
    pub async fn resolve_projection(
        &self,
        read: Permit<'_, Read>,
        name: &str,
        version: Option<i64>,
        revision: Option<i64>,
    ) -> Result<ResolvedProjection, Fault> {
        self.check_graph(read)?;
        if let Some(rev) = revision
            && rev < 0
        {
            return Err(Fault::bad_request(format!(
                "revision must be non-negative, got {rev}"
            )));
        }
        let projection = self.get_projection(read, name, version).await?;
        if projection.deleted {
            return Err(not_found(&projection.name));
        }
        let definition =
            ProjectionDefinition::parse(&projection.definition).map_err(Fault::internal)?;
        let current = self.storage().graph_revision().await?.unwrap_or(0);
        let revision = revision.unwrap_or(current);
        if revision > current {
            return Err(Fault::bad_request(format!(
                "revision {revision} is ahead of the graph, which is at {current}"
            )));
        }
        let nodes = self.storage().nodes_at(Some(revision)).await?;
        let edges = self.storage().edges_at(Some(revision)).await?;
        Ok(ResolvedProjection {
            projection,
            revision,
            subgraph: definition.resolve(&nodes, &edges),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bfm_core::access::{Access, GraphName, OntologyAdmin, Read};
    use bfm_core::compat::Env;
    use bfm_core::graph::types::{Edge, Node};
    use bfm_store::port::StorageLike;
    use bfm_store::postgres::PostgresStorage;
    use bfm_store::testing::TempDir;
    use serde_json::json;

    use super::*;
    use crate::config::parse_config;
    use crate::service::{Clock, ServiceDeps};
    use crate::test_support::temp_dir;

    fn open_service(dir: &TempDir) -> MemoryService<PostgresStorage> {
        let raw = json!({"data_dir": dir.path(), "default_ontology": "none"});
        let cfg =
            parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
        deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
        MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))
    }

    fn node(kind: &str, valid_at: Option<&str>, invalid_at: Option<&str>) -> Node {
        Node {
            kind: kind.to_owned(),
            valid_at: valid_at.map(str::to_owned),
            invalid_at: invalid_at.map(str::to_owned),
            ..Node::default()
        }
    }

    fn edge(kind: &str, from: &str, to: &str, valid_at: Option<&str>) -> Edge {
        Edge {
            kind: kind.to_owned(),
            from: from.to_owned(),
            to: to.to_owned(),
            valid_at: valid_at.map(str::to_owned),
            ..Edge::default()
        }
    }

    #[tokio::test]
    async fn embedded_service_stores_versions_and_resolves_deterministically() {
        let dir = temp_dir("bfm-proj-svc-");
        let svc = open_service(&dir);
        let access = Access::full("embedded");
        let graph = GraphName::default();
        let other = GraphName::parse("other").unwrap_or_else(|| panic!("graph name"));
        let admin: Permit<'_, OntologyAdmin> =
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
        let read: Permit<'_, Read> = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
        let wrong_read: Permit<'_, Read> = access.permit(&other).unwrap_or_else(|e| panic!("{e}"));

        // Wrong-graph permit is refused even for embedded callers.
        assert_eq!(
            svc.list_projections(wrong_read)
                .await
                .err()
                .map(|f| f.to_string()),
            Some("permit is for graph other, not default".to_owned())
        );

        let a = svc
            .storage()
            .add_node(node("person", Some("2024-01-01"), None))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let b = svc
            .storage()
            .add_node(node("person", Some("2024-01-01"), None))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let e1 = svc
            .storage()
            .add_edge(edge("knows", &a.id, &b.id, Some("2024-06-01")))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let rev1 = svc
            .storage()
            .graph_revision()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or(0);

        // Advance graph to rev2 with an extra node and edge.
        let c = svc
            .storage()
            .add_node(node("person", Some("2025-01-01"), None))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let _e2 = svc
            .storage()
            .add_edge(edge("knows", &b.id, &c.id, Some("2025-02-01")))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let rev2 = svc
            .storage()
            .graph_revision()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or(0);
        assert!(rev2 > rev1);

        let (v1, written) = svc
            .put_projection(
                admin,
                "social",
                &json!({
                    "node_types": ["person"],
                    "edge_types": { "knows": 2.5 },
                    "temporal": { "kind": "any" }
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(written);
        assert_eq!(v1.version, 1);

        // Update projection to v2 with an as_of temporal filter.
        let (v2, written) = svc
            .put_projection(
                admin,
                "social",
                &json!({
                    "node_types": ["person"],
                    "edge_types": { "knows": 1.0 },
                    "temporal": { "kind": "as_of", "at": "2024-12-01" }
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(written);
        assert_eq!(v2.version, 2);

        // Resolving v1 at rev1 vs rev2 yields deterministic subgraphs across repeats.
        let r1a = svc
            .resolve_projection(read, "social", Some(1), Some(rev1))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let r1b = svc
            .resolve_projection(read, "social", Some(1), Some(rev1))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r1a, r1b);
        assert_eq!(r1a.subgraph.digest(), r1b.subgraph.digest());
        assert_eq!(r1a.subgraph.nodes.len(), 2);
        assert_eq!(r1a.subgraph.edges.len(), 1);
        assert_eq!(r1a.subgraph.edges[0].id, e1.id);
        assert!((r1a.subgraph.edges[0].weight - 2.5).abs() < f64::EPSILON);

        // Resolving v2 at rev2 applies the 2024-12-01 temporal constraint, excluding c & e2.
        let r2 = svc
            .resolve_projection(read, "social", None, Some(rev2))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r2.projection.version, 2);
        assert_eq!(r2.subgraph.nodes.len(), 2);
        assert_eq!(r2.subgraph.edges.len(), 1);
        assert!((r2.subgraph.edges[0].weight - 1.0).abs() < f64::EPSILON);

        // Deleting retires live version, yet pinned v1 at rev1 resolves identically.
        assert!(
            svc.delete_projection(admin, "social")
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        );
        assert!(
            svc.resolve_projection(read, "social", None, None)
                .await
                .is_err()
        );
        assert!(
            svc.resolve_projection(read, "social", Some(3), None)
                .await
                .is_err()
        );
        let r1_after = svc
            .resolve_projection(read, "social", Some(1), Some(rev1))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r1_after.subgraph, r1a.subgraph);
        assert_eq!(r1_after.subgraph.digest(), r1a.subgraph.digest());
    }
}
