#pragma once

#include <memory>
#include <string>
#include <billing/gateway.hpp>

namespace billing {

/// Coordinates payment authorization and ledger persistence.
class LedgerService {
public:
    explicit LedgerService(std::shared_ptr<PaymentGateway> gateway);

    bool record_charge(const std::string& order_id, int amount_cents);
    static int compute_fee_cents(int amount_cents);

private:
    std::shared_ptr<PaymentGateway> gateway_;
};

} // namespace billing
