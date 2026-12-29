package com.acme.billing;

import io.grpc.stub.StreamObserver;

/**
 * Java gRPC server implementation of billing.v1.BillingService.
 */
public class BillingServiceImpl extends BillingServiceGrpc.BillingServiceImplBase {
    private final OrderRepository orderRepository;

    public BillingServiceImpl(OrderRepository orderRepository) {
        this.orderRepository = orderRepository;
    }

    /**
     * Handles BillingService.Charge RPC requests and records the order charge.
     */
    @Override
    public void charge(ChargeRequest request, StreamObserver<ChargeResponse> responseObserver) {
        orderRepository.recordCharge(request.getOrderId(), request.getAmount().getAmountCents());
        responseObserver.onCompleted();
    }
}
