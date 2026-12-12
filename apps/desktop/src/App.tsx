import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  Cpu,
  HardDrive,
  KeyRound,
  Network,
  Plus,
  RefreshCw,
  Server,
  ShieldCheck,
  Terminal,
  Wifi,
  WifiOff,
} from "lucide-react";
import type { DashboardState, DiscoveredMachine } from "./types";

const isTauri = () =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export default function App() {
  const [state, setState] = useState<DashboardState | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<DiscoveredMachine | null>(null);
  const [showAddHost, setShowAddHost] = useState(false);
  const [alias, setAlias] = useState("");
  const [host, setHost] = useState("");
  const [sshUser, setSshUser] = useState("");
  const [sshPort, setSshPort] = useState("22");

  const refresh = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      if (isTauri()) {
        const res = await invoke<DashboardState>("get_dashboard_state");
        setState(res);
      } else {
        setState({
          version: "0.1.0",
          protocol_version: 1,
          secret_backend: "macos-keychain",
          mount_root: "~/AgentBridge",
          identity: {
            device_id: "ab_preview00000000",
            hostname: "local-dev",
            public_key_b64: "preview",
            cert_fingerprint: "0000000000000000",
          },
          discovery: {
            tailscale: {
              provider: "tailscale",
              available: true,
              running: true,
              detail: "Running",
              self_ip: "100.101.153.52",
              tailnet: "tailnet.ts.net",
            },
            ssh_fallback: {
              provider: "ssh-fallback",
              available: true,
              running: true,
              detail: "~/.ssh/config: present, manual hosts: 0",
              self_ip: null,
              tailnet: null,
            },
            machines: [],
          },
        });
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const handleAddHost = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!alias.trim() || !host.trim()) return;
    try {
      const updated = await invoke<DashboardState>("add_manual_host", {
        input: {
          alias: alias.trim(),
          host: host.trim(),
          ssh_user: sshUser.trim() || null,
          ssh_port: Number(sshPort) || 22,
          companion_port: 48721,
        },
      });
      setState(updated);
      setAlias("");
      setHost("");
      setSshUser("");
      setSshPort("22");
      setShowAddHost(false);
    } catch (err) {
      setError(String(err));
    }
  };

  const remoteMachines = (state?.discovery.machines ?? []).filter(
    (m) => !m.is_self
  );

  return (
    <div className="min-h-screen bg-zinc-950 text-zinc-100 flex flex-col">
      {/* Top Bar */}
      <header className="border-b border-zinc-800/80 bg-zinc-950/90 backdrop-blur px-6 py-3.5 flex items-center justify-between">
        <div className="flex items-center gap-3">
          <div className="h-9 w-9 rounded-xl bg-sky-500/15 border border-sky-500/30 flex items-center justify-center text-sky-400">
            <Network className="w-5 h-5" />
          </div>
          <div>
            <div className="flex items-center gap-2">
              <h1 className="text-base font-semibold tracking-tight">
                AgentBridge
              </h1>
              <span className="text-[11px] font-mono px-1.5 py-0.5 rounded bg-zinc-800 text-zinc-400">
                v{state?.version ?? "0.1.0"}
              </span>
            </div>
            <p className="text-xs text-zinc-400">
              Kextless remote workspace mounts &amp; controlled remote execution
            </p>
          </div>
        </div>

        <div className="flex items-center gap-2.5">
          {state && (
            <div className="hidden md:flex items-center gap-2 px-3 py-1.5 rounded-lg bg-zinc-900 border border-zinc-800 text-xs">
              <KeyRound className="w-3.5 h-3.5 text-sky-400" />
              <span className="font-mono text-zinc-300">
                {state.identity.device_id}
              </span>
              <span className="text-zinc-600">|</span>
              <span className="text-zinc-400">{state.secret_backend}</span>
            </div>
          )}
          <button
            onClick={() => setShowAddHost(true)}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-zinc-900 hover:bg-zinc-800 border border-zinc-700/80 text-xs font-medium text-zinc-200 transition"
          >
            <Plus className="w-3.5 h-3.5" />
            Add Host
          </button>
          <button
            onClick={() => void refresh()}
            disabled={loading}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-sky-500/15 hover:bg-sky-500/25 border border-sky-500/30 text-xs font-medium text-sky-300 transition disabled:opacity-50"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
            Refresh
          </button>
        </div>
      </header>

      {/* Main Content */}
      <main className="flex-1 grid grid-cols-1 lg:grid-cols-12 gap-6 p-6 max-w-7xl w-full mx-auto">
        {/* Left column: Status + Discovered Machines */}
        <section className="lg:col-span-5 flex flex-col gap-4">
          {/* Network Provider Status Cards */}
          <div className="grid grid-cols-2 gap-3">
            <div className="rounded-xl border border-zinc-800 bg-zinc-900/60 p-3.5">
              <div className="flex items-center justify-between mb-1.5">
                <span className="text-xs font-medium text-zinc-400">
                  Tailscale
                </span>
                <span
                  className={`inline-flex items-center gap-1 text-[11px] font-medium px-2 py-0.5 rounded-full ${
                    state?.discovery.tailscale.running
                      ? "bg-emerald-500/15 text-emerald-400 border border-emerald-500/30"
                      : "bg-amber-500/15 text-amber-400 border border-amber-500/30"
                  }`}
                >
                  {state?.discovery.tailscale.running ? (
                    <Wifi className="w-3 h-3" />
                  ) : (
                    <WifiOff className="w-3 h-3" />
                  )}
                  {state?.discovery.tailscale.running ? "Running" : "Offline"}
                </span>
              </div>
              <div className="font-mono text-xs text-zinc-200 truncate">
                {state?.discovery.tailscale.self_ip ?? "Not connected"}
              </div>
              <div className="text-[11px] text-zinc-500 truncate mt-0.5">
                {state?.discovery.tailscale.tailnet ??
                  state?.discovery.tailscale.detail ??
                  "-"}
              </div>
            </div>

            <div className="rounded-xl border border-zinc-800 bg-zinc-900/60 p-3.5">
              <div className="flex items-center justify-between mb-1.5">
                <span className="text-xs font-medium text-zinc-400">
                  Mount Root
                </span>
                <HardDrive className="w-3.5 h-3.5 text-zinc-400" />
              </div>
              <div className="font-mono text-xs text-zinc-200 truncate">
                {state?.mount_root ?? "~/AgentBridge"}
              </div>
              <div className="text-[11px] text-zinc-500 truncate mt-0.5">
                0 active mounts
              </div>
            </div>
          </div>

          {error && (
            <div className="rounded-xl border border-rose-500/40 bg-rose-500/10 p-3 text-xs text-rose-300">
              {error}
            </div>
          )}

          {/* Machine List */}
          <div className="rounded-xl border border-zinc-800 bg-zinc-900/50 overflow-hidden flex-1 flex flex-col">
            <div className="px-4 py-3 border-b border-zinc-800 flex items-center justify-between">
              <h2 className="text-xs font-semibold uppercase tracking-wider text-zinc-400">
                Discovered Machines ({remoteMachines.length})
              </h2>
              <span className="text-[11px] text-zinc-500">
                Tailscale + SSH Fallback
              </span>
            </div>

            <div className="divide-y divide-zinc-800/70 overflow-y-auto">
              {remoteMachines.length === 0 ? (
                <div className="p-8 text-center text-xs text-zinc-500">
                  No remote machines discovered yet. Connect Tailscale or add a
                  manual SSH host.
                </div>
              ) : (
                remoteMachines.map((m) => {
                  const isSelected = selected?.id === m.id;
                  return (
                    <button
                      key={m.id}
                      onClick={() => setSelected(m)}
                      className={`w-full text-left px-4 py-3 flex items-center justify-between gap-3 transition ${
                        isSelected
                          ? "bg-sky-500/10 border-l-2 border-l-sky-400"
                          : "hover:bg-zinc-800/40"
                      }`}
                    >
                      <div className="min-w-0">
                        <div className="flex items-center gap-2">
                          <span
                            className={`h-2 w-2 rounded-full shrink-0 ${
                              m.online ? "bg-emerald-400" : "bg-zinc-600"
                            }`}
                          />
                          <span className="text-sm font-medium text-zinc-100 truncate">
                            {m.name}
                          </span>
                          <span className="text-[10px] font-mono uppercase px-1.5 py-0.5 rounded bg-zinc-800 text-zinc-400">
                            {m.source}
                          </span>
                        </div>
                        <div className="text-xs font-mono text-zinc-400 truncate mt-0.5 pl-4">
                          {m.primary_address}
                          {m.os ? ` · ${m.os}` : ""}
                        </div>
                      </div>
                      <span
                        className={`text-[11px] px-2 py-0.5 rounded-full shrink-0 ${
                          m.paired
                            ? "bg-sky-500/15 text-sky-300 border border-sky-500/30"
                            : "bg-zinc-800 text-zinc-400"
                        }`}
                      >
                        {m.paired ? "Paired" : "Unpaired"}
                      </span>
                    </button>
                  );
                })
              )}
            </div>
          </div>
        </section>

        {/* Right column: Machine Detail */}
        <section className="lg:col-span-7 rounded-xl border border-zinc-800 bg-zinc-900/50 p-6 flex flex-col">
          {selected ? (
            <div className="flex flex-col gap-5">
              <div className="flex items-start justify-between gap-4 border-b border-zinc-800 pb-4">
                <div className="flex items-center gap-3">
                  <div className="h-10 w-10 rounded-xl bg-zinc-800 border border-zinc-700 flex items-center justify-center text-sky-400">
                    <Server className="w-5 h-5" />
                  </div>
                  <div>
                    <h2 className="text-lg font-semibold">{selected.name}</h2>
                    <p className="text-xs font-mono text-zinc-400">
                      {selected.dns_name ?? selected.primary_address}
                    </p>
                  </div>
                </div>
                <span
                  className={`inline-flex items-center gap-1.5 text-xs px-2.5 py-1 rounded-full ${
                    selected.paired
                      ? "bg-emerald-500/15 text-emerald-300 border border-emerald-500/30"
                      : "bg-zinc-800 text-zinc-300"
                  }`}
                >
                  <ShieldCheck className="w-3.5 h-3.5" />
                  {selected.paired ? "mTLS Paired" : "Not Paired"}
                </span>
              </div>

              <div className="grid grid-cols-2 sm:grid-cols-3 gap-3 text-xs">
                <div className="rounded-lg bg-zinc-950/70 border border-zinc-800 p-3">
                  <div className="text-zinc-500 mb-1">Primary IP</div>
                  <div className="font-mono text-zinc-200">
                    {selected.primary_address}
                  </div>
                </div>
                <div className="rounded-lg bg-zinc-950/70 border border-zinc-800 p-3">
                  <div className="text-zinc-500 mb-1">OS / Platform</div>
                  <div className="font-mono text-zinc-200">
                    {selected.os ?? "unknown"}
                  </div>
                </div>
                <div className="rounded-lg bg-zinc-950/70 border border-zinc-800 p-3">
                  <div className="text-zinc-500 mb-1">Companion Port</div>
                  <div className="font-mono text-zinc-200">
                    {selected.companion_port}
                  </div>
                </div>
              </div>

              <div className="rounded-xl border border-dashed border-zinc-800 bg-zinc-950/40 p-5 text-xs text-zinc-400 flex items-center gap-3">
                <Terminal className="w-4 h-4 text-sky-400 shrink-0" />
                <span>
                  Pair with <code className="text-zinc-200">agentbridge-companion</code>{" "}
                  on this machine to browse permitted workspaces, mount locally under{" "}
                  <code className="text-zinc-200">~/AgentBridge/{selected.name}/</code>,
                  and execute remote commands.
                </span>
              </div>
            </div>
          ) : (
            <div className="flex-1 flex flex-col items-center justify-center text-center gap-3 py-12">
              <div className="h-12 w-12 rounded-2xl bg-zinc-800/80 border border-zinc-700/60 flex items-center justify-center text-zinc-400">
                <Cpu className="w-6 h-6" />
              </div>
              <div>
                <h2 className="text-sm font-medium text-zinc-200">
                  Select a remote machine
                </h2>
                <p className="text-xs text-zinc-500 mt-1 max-w-sm">
                  Choose a Tailscale peer or SSH host from the left to inspect
                  companion status, pair with mTLS, mount workspaces, or run
                  remote commands.
                </p>
              </div>
            </div>
          )}
        </section>
      </main>

      {/* Add Manual Host Modal */}
      {showAddHost && (
        <div className="fixed inset-0 bg-black/70 backdrop-blur-sm flex items-center justify-center p-4 z-50">
          <form
            onSubmit={handleAddHost}
            className="w-full max-w-md rounded-2xl border border-zinc-800 bg-zinc-900 p-5 shadow-2xl flex flex-col gap-4"
          >
            <div>
              <h3 className="text-sm font-semibold">Add Manual SSH Host</h3>
              <p className="text-xs text-zinc-400 mt-0.5">
                Connect without Tailscale using SSH tunneling or direct private
                network access.
              </p>
            </div>
            <div className="flex flex-col gap-3 text-xs">
              <label className="flex flex-col gap-1">
                <span className="text-zinc-400">Friendly Alias</span>
                <input
                  value={alias}
                  onChange={(e) => setAlias(e.target.value)}
                  placeholder="ubuntu-dev"
                  required
                  className="rounded-lg bg-zinc-950 border border-zinc-800 px-3 py-2 text-zinc-100 focus:outline-none focus:border-sky-500"
                />
              </label>
              <label className="flex flex-col gap-1">
                <span className="text-zinc-400">Host / IP</span>
                <input
                  value={host}
                  onChange={(e) => setHost(e.target.value)}
                  placeholder="100.x.y.z or 127.0.0.1"
                  required
                  className="rounded-lg bg-zinc-950 border border-zinc-800 px-3 py-2 text-zinc-100 font-mono focus:outline-none focus:border-sky-500"
                />
              </label>
              <div className="grid grid-cols-2 gap-3">
                <label className="flex flex-col gap-1">
                  <span className="text-zinc-400">SSH User (optional)</span>
                  <input
                    value={sshUser}
                    onChange={(e) => setSshUser(e.target.value)}
                    placeholder="ubuntu"
                    className="rounded-lg bg-zinc-950 border border-zinc-800 px-3 py-2 text-zinc-100 font-mono focus:outline-none focus:border-sky-500"
                  />
                </label>
                <label className="flex flex-col gap-1">
                  <span className="text-zinc-400">SSH Port</span>
                  <input
                    value={sshPort}
                    onChange={(e) => setSshPort(e.target.value)}
                    type="number"
                    className="rounded-lg bg-zinc-950 border border-zinc-800 px-3 py-2 text-zinc-100 font-mono focus:outline-none focus:border-sky-500"
                  />
                </label>
              </div>
            </div>
            <div className="flex justify-end gap-2 pt-2">
              <button
                type="button"
                onClick={() => setShowAddHost(false)}
                className="px-3 py-1.5 rounded-lg bg-zinc-800 hover:bg-zinc-700 text-xs text-zinc-300"
              >
                Cancel
              </button>
              <button
                type="submit"
                className="px-3.5 py-1.5 rounded-lg bg-sky-500 hover:bg-sky-400 text-xs font-medium text-zinc-950"
              >
                Save Host
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
