<?php

namespace Tests;

use App\Billing\InvoiceService;
use App\Billing\LedgerService;
use PHPUnit\Framework\TestCase;

class OrderControllerTest extends TestCase
{
    public function testFinalizesInvoice(): void
    {
        $service = new InvoiceService(new LedgerService());
        $service->finalize('ord-1');
    }
}
