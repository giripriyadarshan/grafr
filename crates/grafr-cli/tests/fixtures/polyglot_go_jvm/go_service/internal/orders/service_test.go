package orders

import "testing"

func TestCreateOrder(t *testing.T) {
	svc := NewOrderService(&SqlOrderRepo{}, nil)
	_ = svc.CreateOrder("ord-test", 500)
}
