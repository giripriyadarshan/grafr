from pydantic import BaseModel


class RefundEventPayload(BaseModel):
    order_id: str
    amount_cents: int
