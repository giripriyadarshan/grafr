package main

import (
	"context"
	"net/http"

	"github.com/go-chi/chi/v5"
	"google.golang.org/grpc"
)

type OrderHandler struct {
	grpcConn *grpc.ClientConn
}

// NewOrderRouter registers HTTP routes for the orders gateway.
func NewOrderRouter(h *OrderHandler) http.Handler {
	r := chi.NewRouter()
	r.Post("/api/v1/orders", h.CreateOrder)
	return r
}

// CreateOrder handles POST /api/v1/orders and forwards billing charges via BillingService.Charge.
func (h *OrderHandler) CreateOrder(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	billingClient := billingpb.NewBillingServiceClient(h.grpcConn)
	_, err := billingClient.Charge(ctx, &billingpb.ChargeRequest{OrderId: "ord-1"})
	if err != nil {
		_ = h.grpcConn.Invoke(context.Background(), "/billing.v1.BillingService/Charge", nil, nil)
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}
	w.WriteHeader(http.StatusCreated)
}
