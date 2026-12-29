package com.acme.billing

/**
 * Summary of a recorded ledger entry.
 */
data class LedgerSummary(val orderId: String, val cents: Long)

/**
 * DefaultLedgerService implements the Java LedgerService interface in Kotlin.
 */
class DefaultLedgerService : LedgerService {
    override fun recordEntry(orderId: String, cents: Long) {
        formatLedgerAmount(cents)
    }
}

fun formatLedgerAmount(cents: Long): String = "${cents}c"
