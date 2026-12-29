// Package main bootstraps the Go orders HTTP microservice.
package main

import (
	"github.com/go-chi/chi/v5"
	_ "github.com/jackc/pgx/v5/stdlib"

	"example.com/acme/orders/internal/events"
	orderpkg "example.com/acme/orders/internal/orders"
)

func main() {
	repo := &orderpkg.SqlOrderRepo{}
	bus := &events.KafkaPublisher{}
	svc := orderpkg.NewOrderService(repo, bus)
	h := orderpkg.NewOrderHandler(svc)
	r := chi.NewRouter()
	orderpkg.RegisterRoutes(r, h)
}
