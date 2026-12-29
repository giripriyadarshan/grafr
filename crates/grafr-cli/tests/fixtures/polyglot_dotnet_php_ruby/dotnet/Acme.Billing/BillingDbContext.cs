using MassTransit;
using Microsoft.EntityFrameworkCore;

namespace Acme.Billing;

public class BillingDbContext : DbContext
{
    public DbSet<OrderEntity> Orders { get; set; } = null!;
}

public class OrderBillingService
{
    private readonly BillingDbContext _db;
    private readonly IPublishEndpoint _bus;
    private readonly IPaymentGateway _gateway;

    public OrderBillingService(BillingDbContext db, IPublishEndpoint bus, IPaymentGateway gateway)
    {
        _db = db;
        _bus = bus;
        _gateway = gateway;
    }

    public bool SettleOrder(string orderId, decimal amount)
    {
        var ok = _gateway.Charge(orderId, amount);
        _db.Orders.Add(new OrderEntity { Id = orderId, Total = amount });
        _bus.Publish(new OrderCreated(orderId, amount));
        return ok;
    }
}

public class OrderCreatedConsumer : IConsumer<OrderCreated>
{
    public void Consume(OrderCreated message)
    {
    }
}
