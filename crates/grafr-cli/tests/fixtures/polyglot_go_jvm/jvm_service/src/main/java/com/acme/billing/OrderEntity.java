package com.acme.billing;

import jakarta.persistence.Entity;
import jakarta.persistence.Id;
import jakarta.persistence.Table;

/**
 * OrderEntity maps to the orders SQL table.
 */
@Entity
@Table(name = "orders")
public class OrderEntity {
    @Id
    private String id;
    private long totalCents;
}
