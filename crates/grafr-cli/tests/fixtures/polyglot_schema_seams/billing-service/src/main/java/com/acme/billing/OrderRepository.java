package com.acme.billing;

/**
 * Repository persisting charged orders into the SQL orders table.
 */
public class OrderRepository {
    /**
     * Inserts a charged order row into the orders table.
     */
    public void recordCharge(String orderId, long amountCents) {
        String sql = "INSERT INTO orders (order_id, amount_cents, status) VALUES (?, ?, 'CHARGED')";
        executeUpdate(sql, orderId, amountCents);
    }

    private void executeUpdate(String sql, String orderId, long amountCents) {
        // JDBC execution stub
    }
}
