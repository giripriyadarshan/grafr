#include <gtest/gtest.h>
#include <memory>
#include <billing/ledger.hpp>
#include <billing/stripe_gateway.hpp>

class LedgerServiceTest : public ::testing::Test {
protected:
    std::shared_ptr<billing::StripeGateway> gateway_;
};

TEST_F(LedgerServiceTest, RecordsValidCharge) {
    auto gw = std::make_shared<billing::StripeGateway>("sk_test_123");
    billing::LedgerService ledger(gw);
    EXPECT_TRUE(ledger.record_charge("ord_1", 1000));
}

TEST(LedgerFeeTest, ComputesFeeCents) {
    EXPECT_EQ(billing::LedgerService::compute_fee_cents(3000), 100);
}
