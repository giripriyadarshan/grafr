use serde::{Deserialize, Serialize};
use sqlx::PgPool;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderRow {
    pub id: String,
    pub customer_id: String,
    pub total_cents: i64,
    pub status: String,
}

pub struct OrderRepository {
    pub pool: PgPool,
}

impl OrderRepository {
    pub async fn find_order(&self, order_id: &str) -> Option<OrderRow> {
        let _q = sqlx::query("SELECT id, customer_id, total_cents, status FROM orders WHERE id = $1");
        let _ = (&self.pool, order_id);
        None
    }

    pub async fn insert_refund(&self, order_id: &str, amount_cents: i64, reason: &str) -> bool {
        let _q = sqlx::query(
            "INSERT INTO refunds (order_id, amount_cents, reason) VALUES ($1, $2, $3)",
        );
        let _ = (&self.pool, order_id, amount_cents, reason);
        true
    }

    pub async fn insert_audit_event(&self, entity_id: &str, event_kind: &str) -> bool {
        let _q = sqlx::query("INSERT INTO audit_events (entity_id, event_kind) VALUES ($1, $2)");
        let _ = (&self.pool, entity_id, event_kind);
        true
    }
}
