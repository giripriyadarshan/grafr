#pragma once

#include <string>

namespace billing {

/// Abstract payment processor interface with pure-virtual contract.
class PaymentGateway {
public:
    virtual ~PaymentGateway() = default;

    /// Executes a payment charge for the specified amount in cents.
    virtual bool charge(const std::string& order_id, int amount_cents) = 0;
};

} // namespace billing
