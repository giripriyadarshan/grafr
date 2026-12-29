class ReceiptJob
  include Sidekiq::Job

  def perform(order_id)
    Order.where(id: order_id)
  end
end
