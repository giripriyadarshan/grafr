package orders

import "example.com/acme/orders/internal/ports"

// OrderService orchestrates order creation and lookup.
type OrderService struct {
	repo *SqlOrderRepo
	bus  ports.EventBus
}

func NewOrderService(repo *SqlOrderRepo, bus ports.EventBus) *OrderService {
	return &OrderService{repo: repo, bus: bus}
}

// CreateOrder saves an order and publishes an order-created event.
func (s *OrderService) CreateOrder(id string, totalCents int64) error {
	if err := s.repo.SaveOrder(id, totalCents); err != nil {
		return err
	}
	return s.bus.PublishOrderCreated(id)
}

// GetOrder loads an order by identifier.
func (s *OrderService) GetOrder(id string) error {
	return s.repo.LoadOrder(id)
}
