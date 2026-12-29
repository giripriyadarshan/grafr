module Billing
  class CheckoutService
    def refund_order(order_id)
      service = Billing::RefundService.new
      service.call(order_id)
    end
  end
end
