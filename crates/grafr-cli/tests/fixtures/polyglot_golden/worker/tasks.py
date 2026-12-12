from celery import shared_task
import httpx
from .models import RefundEventPayload
from .reconciler import reconcile_refund_settlement


@shared_task(name="events.refunds.created")
def handle_refund_created(raw_event: dict, cursor=None, recorder=None) -> int:
    order_id = raw_event.get("order_id", "")
    httpx.get(f"/api/orders/{order_id}")
    payload = RefundEventPayload(order_id=order_id, amount_cents=500)
    return reconcile_refund_settlement(cursor, payload, recorder)
