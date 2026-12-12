import axios from 'axios';

export interface OrderDto {
  id: string;
  customerId: string;
  totalCents: number;
  status: string;
}

export interface RefundRequestDto {
  orderId: string;
  amountCents: number;
}

export async function fetchOrderById(id: string, monitor?: any): Promise<OrderDto> {
  if (monitor) {
    monitor.trackClientLatency('orders.get');
  }
  const response = await fetch(`/api/orders/${id}`);
  return response.json();
}

export async function requestOrderRefund(payload: RefundRequestDto): Promise<boolean> {
  const res = await axios.post('/api/refunds', payload);
  return Boolean(res);
}
