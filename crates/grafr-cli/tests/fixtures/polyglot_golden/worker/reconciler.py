from .models import RefundEventPayload


def reconcile_refund_settlement(cursor, payload: RefundEventPayload, recorder) -> int:
    cursor.execute("SELECT id, status FROM orders WHERE status = 'refund_pending'")
    cursor.execute("SELECT order_id, amount_cents FROM refunds WHERE settled = false")
    cursor.execute("SELECT entity_id, event_kind FROM audit_events WHERE archived = false")
    recorder.record_worker_lag("refunds")
    return payload.amount_cents
