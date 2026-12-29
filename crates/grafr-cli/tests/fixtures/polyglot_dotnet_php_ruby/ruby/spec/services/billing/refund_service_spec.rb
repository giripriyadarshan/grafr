RSpec.describe Billing::RefundService do
  it 'issues a refund' do
    svc = Billing::RefundService.new
    svc.call('ord-1')
  end
end
