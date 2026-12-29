var builder = WebApplication.CreateBuilder(args);
var app = builder.Build();

app.MapGet("/api/health", () => "ok");
app.MapPost("/api/orders/quick", QuickSettle);

static bool QuickSettle(OrderBillingService billing, string orderId)
{
    return billing.SettleOrder(orderId, 10m);
}
