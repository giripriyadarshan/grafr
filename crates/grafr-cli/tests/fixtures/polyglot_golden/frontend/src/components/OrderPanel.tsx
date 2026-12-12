import React, { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { fetchOrderById, requestOrderRefund, type OrderDto } from '../api/ordersClient';

export function OrderPanel(props: { orderId: string }) {
  const [submitted, setSubmitted] = useState(false);
  const query = useQuery({
    queryKey: ['order', props.orderId],
    queryFn: () => fetchOrderById(props.orderId),
  });

  async function submitRefundForOrder(order: OrderDto): Promise<void> {
    const ok = await requestOrderRefund({
      orderId: order.id,
      amountCents: order.totalCents,
    });
    setSubmitted(ok);
  }

  return (
    <section
      data-react={Boolean(React)}
      data-submitted={submitted}
      onClick={() => query.data && submitRefundForOrder(query.data)}
    >
      <h1>Order {props.orderId}</h1>
    </section>
  );
}
