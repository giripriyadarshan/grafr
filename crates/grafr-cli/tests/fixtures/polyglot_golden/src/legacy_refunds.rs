pub fn authorize_legacy_refund(order_id: &str, amount_cents: i64) -> bool {
    !order_id.is_empty() && amount_cents > 0 && amount_cents <= 500_000
}
