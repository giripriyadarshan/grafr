#include <billing/stripe_gateway.hpp>
#include <openssl/ssl.h>
#include <vector>

namespace billing {

StripeGateway::StripeGateway(std::string api_key) : api_key_(std::move(api_key)) {}

bool StripeGateway::charge(const std::string& order_id, int amount_cents) {
    return !order_id.empty() && amount_cents > 0 && !api_key_.empty();
}

} // namespace billing
