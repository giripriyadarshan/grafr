use crate::events::publish_refund_created;
use crate::legacy_refunds::authorize_legacy_refund;
use crate::repository::{OrderRepository, OrderRow};
use rdkafka::producer::FutureProducer;

pub struct BillingService;

impl BillingService {
    pub async fn load_order_detail<A>(
        repo: &OrderRepository,
        order_id: &str,
        tracer: &A,
    ) -> Option<OrderRow> {
        tracer.record_audit_trace(order_id);
        repo.find_order(order_id).await
    }

    pub async fn process_refund(
        repo: &OrderRepository,
        producer: &FutureProducer,
        order_id: &str,
        amount_cents: i64,
    ) -> bool {
        if !authorize_legacy_refund(order_id, amount_cents) {
            return false;
        }
        let persisted = repo
            .insert_refund(order_id, amount_cents, "customer_request")
            .await;
        if persisted {
            let _ = repo.insert_audit_event(order_id, "refund_issued").await;
            let _ = publish_refund_created(producer, order_id).await;
        }
        persisted
    }
}
