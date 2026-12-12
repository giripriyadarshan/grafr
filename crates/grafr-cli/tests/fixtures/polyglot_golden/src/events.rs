use rdkafka::producer::FutureProducer;

pub async fn publish_refund_created(producer: &FutureProducer, order_id: &str) -> bool {
    producer.send("events.refunds.created");
    !order_id.is_empty()
}
