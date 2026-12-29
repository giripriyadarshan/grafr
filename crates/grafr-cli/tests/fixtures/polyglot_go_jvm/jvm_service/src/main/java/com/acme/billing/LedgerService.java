package com.acme.billing;

/**
 * LedgerService records immutable billing ledger entries.
 */
public interface LedgerService {
    void recordEntry(String orderId, long cents);
}
