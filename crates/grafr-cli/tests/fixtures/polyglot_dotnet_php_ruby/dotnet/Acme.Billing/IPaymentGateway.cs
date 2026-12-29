namespace Acme.Billing;

/// <summary>Payment gateway abstraction for order settlement.</summary>
public interface IPaymentGateway
{
    bool Charge(string orderId, decimal amount);
}
