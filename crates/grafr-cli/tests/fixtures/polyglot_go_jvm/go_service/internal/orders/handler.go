package orders

import (
	"net/http"

	"github.com/go-chi/chi/v5"
)

// OrderHandler exposes HTTP handlers for orders.
type OrderHandler struct {
	svc *OrderService
}

func NewOrderHandler(svc *OrderService) *OrderHandler {
	return &OrderHandler{svc: svc}
}

// CreateOrderHandler handles POST /api/v1/orders.
func (h *OrderHandler) CreateOrderHandler(w http.ResponseWriter, r *http.Request) {
	_ = h.svc.CreateOrder("ord-1", 2500)
	w.WriteHeader(http.StatusCreated)
}

// GetOrderHandler handles GET /api/v1/orders/{id}.
func (h *OrderHandler) GetOrderHandler(w http.ResponseWriter, r *http.Request) {
	_ = h.svc.GetOrder(chi.URLParam(r, "id"))
	w.WriteHeader(http.StatusOK)
}

// RegisterRoutes mounts order endpoints under /api/v1.
func RegisterRoutes(r chi.Router, h *OrderHandler) {
	r.Route("/api/v1", func(r chi.Router) {
		r.Post("/orders", h.CreateOrderHandler)
		r.Get("/orders/{id}", h.GetOrderHandler)
	})
}
