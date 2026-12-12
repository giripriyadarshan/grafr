use axum::{
    Json, Router,
    routing::{get, post},
};
use rdkafka::producer::FutureProducer;

use crate::billing::BillingService;
use crate::repository::{OrderRepository, OrderRow};

pub async fn get_order_handler<A>(
    repo: &OrderRepository,
    order_id: &str,
    tracer: &A,
) -> Json<Option<OrderRow>> {
    Json(BillingService::load_order_detail(repo, order_id, tracer).await)
}

pub async fn post_refund_handler(
    repo: &OrderRepository,
    producer: &FutureProducer,
    order_id: &str,
    amount_cents: i64,
) -> Json<bool> {
    Json(BillingService::process_refund(repo, producer, order_id, amount_cents).await)
}

pub fn build_api_router() -> Router {
    Router::new()
        .route("/api/orders/:id", get(get_order_handler))
        .route("/api/refunds", post(post_refund_handler))
}
