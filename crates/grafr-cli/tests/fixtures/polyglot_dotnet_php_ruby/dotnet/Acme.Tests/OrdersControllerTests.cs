using Acme.Billing;
using Xunit;

namespace Acme.Tests;

public class GatewayTests
{
    [Fact]
    public void StripeGatewayChargesPositiveAmount()
    {
        var gw = new StripeGateway();
        Assert.True(gw.Charge("ord-1", 10m));
    }
}
