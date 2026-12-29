package com.acme.billing;

import org.springframework.data.jpa.repository.JpaRepository;
import org.springframework.data.jpa.repository.Query;
import org.springframework.stereotype.Repository;

/**
 * OrderRepository queries persisted orders.
 */
@Repository
public interface OrderRepository extends JpaRepository<OrderEntity, String> {
    @Query("SELECT * FROM orders WHERE id = ?1")
    OrderEntity findOrderById(String id);
}
