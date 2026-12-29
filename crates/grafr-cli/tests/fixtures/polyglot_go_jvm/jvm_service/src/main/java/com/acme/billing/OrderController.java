package com.acme.billing;

import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RestController;

/**
 * OrderController exposes Spring Boot billing endpoints.
 */
@RestController
@RequestMapping("/api/v1/billing")
public class OrderController {
    private final DefaultLedgerService ledger;
    private final OrderRepository repo;

    public OrderController(DefaultLedgerService ledger, OrderRepository repo) {
        this.ledger = ledger;
        this.repo = repo;
    }

    @GetMapping("/orders/{id}")
    public OrderEntity getOrder(@PathVariable String id) {
        return repo.findOrderById(id);
    }

    @PostMapping("/orders")
    public void recordOrderBilling() {
        ledger.recordEntry("ord-1", 2500L);
    }
}
