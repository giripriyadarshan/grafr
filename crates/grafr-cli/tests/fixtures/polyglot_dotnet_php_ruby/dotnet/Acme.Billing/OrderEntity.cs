using System.ComponentModel.DataAnnotations.Schema;

namespace Acme.Billing;

[Table("orders")]
public class OrderEntity
{
    public string Id { get; set; } = string.Empty;
    public decimal Total { get; set; }
}

public record OrderCreated(string OrderId, decimal Total);
