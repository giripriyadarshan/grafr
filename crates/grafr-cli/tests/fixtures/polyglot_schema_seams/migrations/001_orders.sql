-- Canonical orders ledger table.
CREATE TABLE orders (
    order_id VARCHAR(64) PRIMARY KEY,
    amount_cents BIGINT NOT NULL,
    status VARCHAR(32) NOT NULL
);
