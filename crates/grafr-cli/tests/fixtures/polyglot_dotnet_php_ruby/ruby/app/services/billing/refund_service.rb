require 'auditable'

# Handles refund processing and receipt dispatch.
module Billing
  class RefundService
    include Auditable

    def call(order_id)
      order = Order.find_by(id: order_id)
      ReceiptJob.perform_async(order_id)
      order
    end
  end
end
