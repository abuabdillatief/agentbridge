export interface PublicIdentity {
  device_id: string;
  hostname: string;
  public_key_b64: string;
  cert_fingerprint: string;
}

export interface ProviderStatus {
  provider: string;
  available: boolean;
  running: boolean;
  detail: string;
  self_ip: string | null;
  tailnet: string | null;
}

export type DiscoverySource = "tailscale" | "ssh_config" | "manual";

export interface DiscoveredMachine {
  id: string;
  name: string;
  dns_name: string | null;
  addresses: string[];
  primary_address: string;
  os: string | null;
  online: boolean;
  is_self: boolean;
  source: DiscoverySource;
  ssh_user: string | null;
  ssh_port: number;
  companion_port: number;
  paired: boolean;
  paired_machine_id: string | null;
}

export interface DiscoverySnapshot {
  tailscale: ProviderStatus;
  ssh_fallback: ProviderStatus;
  machines: DiscoveredMachine[];
}

export interface DashboardState {
  version: string;
  protocol_version: number;
  secret_backend: string;
  mount_root: string;
  identity: PublicIdentity;
  discovery: DiscoverySnapshot;
}
