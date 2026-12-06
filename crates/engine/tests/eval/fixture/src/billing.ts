export function chargeInvoice(customer: string, cents: number): string {
  return `invoice:${customer}:${cents}`;
}

export function refundInvoice(invoiceId: string): string {
  return `refund:${invoiceId}`;
}
