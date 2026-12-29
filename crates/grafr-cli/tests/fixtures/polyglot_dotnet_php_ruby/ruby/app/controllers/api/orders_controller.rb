module Api
  class OrdersController < ApplicationController
    def index
      Order.all
    end

    def create
      svc = Billing::CheckoutService.new
      svc.refund_order('ord-1')
    end
  end
end
