CREATE TABLE orders (
    id TEXT PRIMARY KEY,
    customer_id TEXT NOT NULL,
    total_cents BIGINT NOT NULL,
    status TEXT NOT NULL
);

CREATE TABLE refunds (
    id BIGSERIAL PRIMARY KEY,
    order_id TEXT NOT NULL,
    amount_cents BIGINT NOT NULL,
    reason TEXT NOT NULL,
    settled BOOLEAN NOT NULL DEFAULT FALSE
);

CREATE TABLE audit_events (
    id BIGSERIAL PRIMARY KEY,
    entity_id TEXT NOT NULL,
    event_kind TEXT NOT NULL,
    archived BOOLEAN NOT NULL DEFAULT FALSE
);
