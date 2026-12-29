// Package ports defines domain interfaces for order persistence and events.
package ports

// OrderStore persists and loads orders.
type OrderStore interface {
	LoadOrder(id string) error
	SaveOrder(id string, totalCents int64) error
}

// EventBus publishes domain events.
type EventBus interface {
	PublishOrderCreated(id string) error
}
