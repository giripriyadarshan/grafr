package events

import (
	"context"

	"github.com/segmentio/kafka-go"
)

// KafkaPublisher publishes domain events to Kafka.
type KafkaPublisher struct {
	writer *kafka.Writer
}

// PublishOrderCreated emits an event onto events.orders.created.
func (p *KafkaPublisher) PublishOrderCreated(id string) error {
	return p.writer.WriteMessages(context.Background(), kafka.Message{
		Topic: "events.orders.created",
		Value: []byte(id),
	})
}
