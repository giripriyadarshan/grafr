<?php

namespace App\Http\Controllers;

use App\Billing\InvoiceService;
use App\Events\OrderPlaced;
use App\Models\Order;
use Symfony\Component\Routing\Annotation\Route;

/**
 * Handles HTTP order lifecycle requests.
 */
#[Route('/api/orders')]
class OrderController
{
    public function __construct(
        private InvoiceService $invoices,
    ) {}

    #[Route('', methods: ['POST'])]
    public function store(string $orderId): void
    {
        Order::create(['id' => $orderId]);
        $this->invoices->finalize($orderId);
        OrderPlaced::dispatch(new OrderPlaced($orderId));
    }
}
