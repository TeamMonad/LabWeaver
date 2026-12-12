-- Support bounded, newest-first administrator pages across monthly partitions.
CREATE INDEX tailnet_flows_history ON resource.tailnet_flows (at DESC, id DESC);
