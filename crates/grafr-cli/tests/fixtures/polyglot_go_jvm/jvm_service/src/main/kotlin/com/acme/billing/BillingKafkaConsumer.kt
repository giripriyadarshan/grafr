package com.acme.billing

import org.springframework.kafka.annotation.KafkaListener

class BillingKafkaConsumer(private val ledger: DefaultLedgerService) {
    @KafkaListener(topics = "events.orders.created")
    fun onOrderCreated(orderId: String) {
        ledger.recordEntry(orderId, 100L)
    }
}
