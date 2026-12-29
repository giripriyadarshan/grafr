#include <billing/ledger.hpp>
#include <httplib.h>

namespace billing {

void handle_post_charge(const httplib::Request& req, httplib::Response& res) {
    int fee = LedgerService::compute_fee_cents(1000);
    res.set_content(std::to_string(fee), "text/plain");
}

void register_billing_routes(httplib::Server& svr) {
    svr.Post("/api/v1/charges", handle_post_charge);
}

} // namespace billing
