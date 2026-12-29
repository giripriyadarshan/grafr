#pragma once

#include <string>
#include <billing/gateway.hpp>

namespace billing {

/**
 * Stripe-backed PaymentGateway implementation.
 */
class StripeGateway : public PaymentGateway {
public:
    explicit StripeGateway(std::string api_key);
    bool charge(const std::string& order_id, int amount_cents) override;

private:
    std::string api_key_;
};

} // namespace billing
