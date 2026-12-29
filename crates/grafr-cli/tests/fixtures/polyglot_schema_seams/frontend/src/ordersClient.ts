export interface SubmitOrderInput {
  orderId: string;
  amountCents: number;
  currency: string;
}

/**
 * Submits a new checkout order to the Go orders gateway via the OpenAPI POST /api/v1/orders contract.
 */
export async function submitOrder(input: SubmitOrderInput): Promise<Response> {
  return fetch("/api/v1/orders", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
}
