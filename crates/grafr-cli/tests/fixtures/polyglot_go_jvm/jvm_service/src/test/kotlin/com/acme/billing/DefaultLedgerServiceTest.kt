package com.acme.billing

import org.junit.jupiter.api.Test

class DefaultLedgerServiceTest {
    @Test
    fun recordsEntryAndFormatsAmount() {
        val svc = DefaultLedgerService()
        svc.recordEntry("ord-kt", 500L)
        formatLedgerAmount(500L)
    }
}
