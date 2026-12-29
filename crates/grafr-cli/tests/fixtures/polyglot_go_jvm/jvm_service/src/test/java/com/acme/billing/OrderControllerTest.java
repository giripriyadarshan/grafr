package com.acme.billing;

import org.junit.jupiter.api.Test;

public class OrderControllerTest {
    @Test
    public void testRecordOrderBilling() {
        DefaultLedgerService svc = new DefaultLedgerService();
        svc.recordEntry("ord-test", 100L);
    }
}
