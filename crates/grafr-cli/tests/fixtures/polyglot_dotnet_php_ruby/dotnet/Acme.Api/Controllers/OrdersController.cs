using Microsoft.AspNetCore.Mvc;

namespace Acme.Api.Controllers;

/// <summary>Exposes order billing endpoints.</summary>
[ApiController]
[Route("api/[controller]")]
public class OrdersController : ControllerBase
{
    private readonly OrderBillingService _billing;

    public OrdersController(OrderBillingService billing)
    {
        _billing = billing;
    }

    [HttpPost("{id}/settle")]
    public IActionResult Settle(string id)
    {
        var ok = _billing.SettleOrder(id, 42.0m);
        return Ok(ok);
    }
}
