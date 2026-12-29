namespace Acme.Billing;

public abstract class BaseGateway
{
    public virtual string ProviderName => "Base";
}

public class StripeGateway : BaseGateway, IPaymentGateway
{
    public bool Charge(string orderId, decimal amount) => !string.IsNullOrEmpty(orderId) && amount > 0;
}
