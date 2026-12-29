<?php

namespace App\Billing;

use App\Traits\Auditable;

class InvoiceService
{
    use Auditable;

    public function __construct(
        private LedgerService $ledger,
    ) {}

    public function finalize(string $orderId): void
    {
        $this->ledger->record($orderId);
        $this->recordAudit('finalize');
    }
}
