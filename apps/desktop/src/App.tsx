import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  Activity,
  Check,
  Copy,
  Cpu,
  FolderOpen,
  HardDrive,
  KeyRound,
  Lock,
  Network,
  Play,
  Plus,
  RefreshCw,
  Server,
  ShieldCheck,
  ShieldOff,
  Terminal,
  Unplug,
  Wifi,
  WifiOff,
} from "lucide-react";
import type {
  ActiveMountInfo,
  DashboardState,
  DiscoveredMachine,
  MachineInfo,
  RemoteExecOutput,
} from "./types";

const isTauri = () =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

function formatBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return "0 B";
  const gb = bytes / 1073741824;
  return `${gb.toFixed(1)} GiB`;
}

// Rich demo snapshot used ONLY when previewed outside Tauri (e.g., plain browser / docs screenshot)
const PREVIEW_STATE: DashboardState = {
  version: "0.1.0",
  protocol_version: 1,
  secret_backend: "macos-keychain",
  mount_root: "~/AgentBridge",
  identity: {
    device_id: "ab_d5b1f2cd27c813c7",
    hostname: "mac-mini.local",
    public_key_b64: "ed25519-pub-preview",
    cert_fingerprint: "366e586d17b1c7aa512543585f23d205",
  },
  discovery: {
    tailscale: {
      provider: "tailscale",
      available: true,
      running: true,
      detail: "Running",
      self_ip: "100.101.153.52",
      tailnet: "tail9aaa72.ts.net",
    },
    ssh_fallback: {
      provider: "ssh-fallback",
      available: true,
      running: true,
      detail: "~/.ssh/config: present, manual hosts: 1",
      self_ip: null,
      tailnet: null,
    },
    machines: [
      {
        id: "nPeerUbuntu",
        name: "ubuntu-dev-01",
        dns_name: "ubuntu-dev-01.tail9aaa72.ts.net",
        addresses: ["100.77.22.10"],
        primary_address: "100.77.22.10",
        os: "linux",
        online: true,
        is_self: false,
        source: "tailscale",
        ssh_user: "devuser",
        ssh_port: 22,
        companion_port: 48721,
        paired: true,
        paired_machine_id: "ab_0d01a209298331c2",
      },
      {
        id: "nPeerGpu",
        name: "gpu-workstation",
        dns_name: "gpu-workstation.tail9aaa72.ts.net",
        addresses: ["100.77.22.44"],
        primary_address: "100.77.22.44",
        os: "linux",
        online: true,
        is_self: false,
        source: "tailscale",
        ssh_user: "ml",
        ssh_port: 22,
        companion_port: 48721,
        paired: false,
        paired_machine_id: null,
      },
      {
        id: "ssh-staging",
        name: "staging-arm64",
        dns_name: null,
        addresses: ["192.168.1.42"],
        primary_address: "192.168.1.42",
        os: "linux",
        online: true,
        is_self: false,
        source: "ssh_config",
        ssh_user: "deploy",
        ssh_port: 2222,
        companion_port: 48721,
        paired: false,
        paired_machine_id: null,
      },
    ],
  },
  active_mounts: [
    {
      id: "ubuntu-dev-01/api-service",
      machine_name: "ubuntu-dev-01",
      workspace_name: "api-service",
      mount_point: "~/AgentBridge/ubuntu-dev-01/api-service",
      backend: "nfsserve-v3",
      read_only: false,
      mounted_at: new Date().toISOString(),
    },
  ],
};

const PREVIEW_MACHINE_INFO: MachineInfo = {
  machine_id: "ab_0d01a209298331c2",
  hostname: "ubuntu-dev-01",
  os: "linux",
  arch: "aarch64",
  companion_version: "0.1.0",
  protocol_version: 1,
  disk_free_bytes: 160000000000,
  disk_total_bytes: 256000000000,
  workspaces: [
    {
      name: "api-service",
      remote_path: "/home/devuser/projects/api-service",
      read_only: false,
    },
    {
      name: "prod-runbooks",
      remote_path: "/home/devuser/docs/runbooks",
      read_only: true,
    },
  ],
};

export default function App() {
  const [state, setState] = useState<DashboardState | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<DiscoveredMachine | null>(null);
  const [machineInfo, setMachineInfo] = useState<MachineInfo | null>(null);
  const [loadingInfo, setLoadingInfo] = useState(false);

  // Pair modal state
  const [showPairModal, setShowPairModal] = useState(false);
  const [pairToken, setPairToken] = useState("");
  const [pairing, setPairing] = useState(false);

  // Add manual host modal
  const [showAddHost, setShowAddHost] = useState(false);
  const [alias, setAlias] = useState("");
  const [host, setHost] = useState("");
  const [sshUser, setSshUser] = useState("");
  const [sshPort, setSshPort] = useState("22");

  // Remote exec state
  const [execWorkspace, setExecWorkspace] = useState("");
  const [execCommand, setExecCommand] = useState("git status --short");
  const [execRunning, setExecRunning] = useState(false);
  const [execResult, setExecResult] = useState<RemoteExecOutput | null>(null);

  // Misc UI
  const [copiedPath, setCopiedPath] = useState<string | null>(null);
  const [showDiagnostics, setShowDiagnostics] = useState(false);

  const refresh = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      if (isTauri()) {
        const res = await invoke<DashboardState>("get_dashboard_state");
        setState(res);
      } else {
        setState(PREVIEW_STATE);
        setSelected((prev) => prev ?? PREVIEW_STATE.discovery.machines[0]);
        setMachineInfo((prev) => prev ?? PREVIEW_MACHINE_INFO);
        setExecWorkspace((prev) => prev || "api-service");
        setExecResult((prev) =>
          prev ?? {
            exec_id: "exec_9f2a1b4c",
            exit_code: 0,
            timed_out: false,
            cancelled: false,
            duration_ms: 84,
            stdout:
              "On branch main\nM  crates/server/src/handler.rs\n?? tests/integration_test.rs\n",
            stderr: "",
          }
        );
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

  const loadMachineInfo = useCallback(async (machine: DiscoveredMachine) => {
    if (!machine.paired) {
      setMachineInfo(null);
      return;
    }
    if (!isTauri()) {
      setMachineInfo(PREVIEW_MACHINE_INFO);
      setExecWorkspace(PREVIEW_MACHINE_INFO.workspaces[0]?.name ?? "");
      return;
    }
    setLoadingInfo(true);
    setError(null);
    try {
      const info = await invoke<MachineInfo>("get_machine_info", {
        machine: machine.paired_machine_id ?? machine.name,
      });
      setMachineInfo(info);
      if (info.workspaces.length > 0) {
        setExecWorkspace(info.workspaces[0].name);
      }
    } catch (err) {
      setError(String(err));
      setMachineInfo(null);
    } finally {
      setLoadingInfo(false);
    }
  }, []);

  const handleSelectMachine = (m: DiscoveredMachine) => {
    setSelected(m);
    setExecResult(null);
    void loadMachineInfo(m);
  };

  const handleAddHost = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!alias.trim() || !host.trim()) return;
    try {
      if (isTauri()) {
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
      }
      setAlias("");
      setHost("");
      setSshUser("");
      setSshPort("22");
      setShowAddHost(false);
    } catch (err) {
      setError(String(err));
    }
  };

  const handlePair = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!selected || !pairToken.trim()) return;
    setPairing(true);
    setError(null);
    try {
      const info = await invoke<MachineInfo>("pair_machine", {
        input: {
          address: selected.primary_address,
          port: selected.companion_port,
          pairing_token: pairToken.trim(),
          name: selected.name,
          ssh_user: selected.ssh_user,
          ssh_port: selected.ssh_port,
        },
      });
      setMachineInfo(info);
      setPairToken("");
      setShowPairModal(false);
      await refresh();
    } catch (err) {
      setError(String(err));
    } finally {
      setPairing(false);
    }
  };

  const handleUnpair = async () => {
    if (!selected) return;
    try {
      const updated = await invoke<DashboardState>("unpair_machine", {
        machine: selected.paired_machine_id ?? selected.name,
      });
      setState(updated);
      setMachineInfo(null);
      setSelected({ ...selected, paired: false, paired_machine_id: null });
    } catch (err) {
      setError(String(err));
    }
  };

  const handleMount = async (wsName: string, readOnly: boolean) => {
    if (!selected) return;
    setError(null);
    try {
      await invoke<ActiveMountInfo>("mount_workspace", {
        input: {
          machine: selected.paired_machine_id ?? selected.name,
          workspace: wsName,
          read_only: readOnly,
        },
      });
      await refresh();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleUnmount = async (mountId: string) => {
    setError(null);
    try {
      await invoke<boolean>("unmount_workspace", { id: mountId });
      await refresh();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleCopyPath = async (p: string) => {
    try {
      await navigator.clipboard.writeText(p);
      setCopiedPath(p);
      setTimeout(() => setCopiedPath(null), 1500);
    } catch {
      // ignore
    }
  };

  const handleRunExec = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!selected || !execWorkspace || !execCommand.trim()) return;
    setExecRunning(true);
    setError(null);
    try {
      if (isTauri()) {
        const res = await invoke<RemoteExecOutput>("run_remote_exec", {
          input: {
            machine: selected.paired_machine_id ?? selected.name,
            workspace: execWorkspace,
            cwd: null,
            argv: ["/bin/sh", "-c", execCommand.trim()],
            timeout_secs: 120,
          },
        });
        setExecResult(res);
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setExecRunning(false);
    }
  };

  const remoteMachines = (state?.discovery.machines ?? []).filter(
    (m) => !m.is_self
  );
  const activeMounts = state?.active_mounts ?? [];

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

        <div className="flex items-center gap-2">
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
            onClick={() => setShowDiagnostics((v) => !v)}
            className={`inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border text-xs font-medium transition ${
              showDiagnostics
                ? "bg-sky-500/15 border-sky-500/40 text-sky-300"
                : "bg-zinc-900 hover:bg-zinc-800 border-zinc-800 text-zinc-300"
            }`}
          >
            <Activity className="w-3.5 h-3.5" />
            Diagnostics
          </button>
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
            <RefreshCw
              className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`}
            />
            Refresh
          </button>
        </div>
      </header>

      {/* Optional Diagnostics Drawer */}
      {showDiagnostics && state && (
        <div className="border-b border-zinc-800 bg-zinc-900/70 px-6 py-3 text-xs">
          <div className="max-w-7xl mx-auto grid grid-cols-2 md:grid-cols-4 gap-4">
            <div>
              <span className="text-zinc-500 block">Protocol / TLS</span>
              <span className="font-mono text-zinc-200">
                v{state.protocol_version} · TLS 1.3 mTLS (Ed25519)
              </span>
            </div>
            <div>
              <span className="text-zinc-500 block">Certificate Fingerprint</span>
              <span className="font-mono text-zinc-200 truncate block">
                {state.identity.cert_fingerprint.slice(0, 24)}…
              </span>
            </div>
            <div>
              <span className="text-zinc-500 block">SSH Fallback</span>
              <span className="font-mono text-zinc-200">
                {state.discovery.ssh_fallback.detail}
              </span>
            </div>
            <div>
              <span className="text-zinc-500 block">Mount Security</span>
              <span className="font-mono text-emerald-400">
                nodev, nosuid, soft, intr
              </span>
            </div>
          </div>
        </div>
      )}

      {/* Main Content */}
      <main className="flex-1 grid grid-cols-1 lg:grid-cols-12 gap-6 p-6 max-w-7xl w-full mx-auto">
        {/* Left column: Status + Discovered Machines + Active Mounts */}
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
                  Active Mounts
                </span>
                <HardDrive className="w-3.5 h-3.5 text-sky-400" />
              </div>
              <div className="font-mono text-xs text-zinc-200 truncate">
                {activeMounts.length} mounted ·{" "}
                {state?.mount_root ?? "~/AgentBridge"}
              </div>
              <div className="text-[11px] text-zinc-500 truncate mt-0.5">
                Kextless NFSv3 / FUSE3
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
                      onClick={() => handleSelectMachine(m)}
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
                            ? "bg-emerald-500/15 text-emerald-300 border border-emerald-500/30"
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

        {/* Right column: Machine Detail + Workspaces + Remote Execution */}
        <section className="lg:col-span-7 flex flex-col gap-5">
          {selected ? (
            <>
              {/* Machine Header Card */}
              <div className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5 flex flex-col gap-4">
                <div className="flex items-start justify-between gap-4 border-b border-zinc-800 pb-4">
                  <div className="flex items-center gap-3">
                    <div className="h-10 w-10 rounded-xl bg-zinc-800 border border-zinc-700 flex items-center justify-center text-sky-400">
                      <Server className="w-5 h-5" />
                    </div>
                    <div>
                      <div className="flex items-center gap-2">
                        <h2 className="text-base font-semibold">
                          {selected.name}
                        </h2>
                        <span
                          className={`inline-flex items-center gap-1 text-[11px] px-2 py-0.5 rounded-full ${
                            selected.paired
                              ? "bg-emerald-500/15 text-emerald-300 border border-emerald-500/30"
                              : "bg-zinc-800 text-zinc-400"
                          }`}
                        >
                          <ShieldCheck className="w-3 h-3" />
                          {selected.paired ? "mTLS Paired" : "Not Paired"}
                        </span>
                      </div>
                      <p className="text-xs font-mono text-zinc-400 mt-0.5">
                        {selected.dns_name ?? selected.primary_address}:
                        {selected.companion_port}
                      </p>
                    </div>
                  </div>

                  <div className="flex items-center gap-2">
                    {selected.paired ? (
                      <button
                        onClick={() => void handleUnpair()}
                        className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-rose-500/10 hover:bg-rose-500/20 border border-rose-500/30 text-xs font-medium text-rose-300 transition"
                      >
                        <ShieldOff className="w-3.5 h-3.5" />
                        Unpair
                      </button>
                    ) : (
                      <button
                        onClick={() => setShowPairModal(true)}
                        className="inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg bg-sky-500 hover:bg-sky-400 text-xs font-semibold text-zinc-950 transition"
                      >
                        <KeyRound className="w-3.5 h-3.5" />
                        Pair Machine
                      </button>
                    )}
                  </div>
                </div>

                {/* Live Telemetry Row */}
                <div className="grid grid-cols-3 gap-3 text-xs">
                  <div className="rounded-lg bg-zinc-950/70 border border-zinc-800 p-3">
                    <div className="text-zinc-500 mb-0.5">OS / Arch</div>
                    <div className="font-mono text-zinc-200">
                      {machineInfo
                        ? `${machineInfo.os}/${machineInfo.arch}`
                        : selected.os ?? "unknown"}
                    </div>
                  </div>
                  <div className="rounded-lg bg-zinc-950/70 border border-zinc-800 p-3">
                    <div className="text-zinc-500 mb-0.5">Remote Disk Free</div>
                    <div className="font-mono text-zinc-200">
                      {machineInfo
                        ? `${formatBytes(machineInfo.disk_free_bytes)} / ${formatBytes(machineInfo.disk_total_bytes)}`
                        : "Pair to inspect"}
                    </div>
                  </div>
                  <div className="rounded-lg bg-zinc-950/70 border border-zinc-800 p-3">
                    <div className="text-zinc-500 mb-0.5">Companion</div>
                    <div className="font-mono text-zinc-200">
                      {machineInfo
                        ? `v${machineInfo.companion_version}`
                        : loadingInfo
                          ? "Connecting…"
                          : "Unpaired"}
                    </div>
                  </div>
                </div>

                {/* Permitted Workspaces */}
                {selected.paired && machineInfo && (
                  <div className="flex flex-col gap-2.5 pt-1">
                    <h3 className="text-xs font-semibold uppercase tracking-wider text-zinc-400">
                      Permitted Workspaces ({machineInfo.workspaces.length})
                    </h3>
                    {machineInfo.workspaces.map((ws) => {
                      const mountId = `${selected.name}/${ws.name}`;
                      const mounted = activeMounts.find(
                        (m) =>
                          m.id === mountId ||
                          (m.machine_name === selected.name &&
                            m.workspace_name === ws.name)
                      );
                      return (
                        <div
                          key={ws.name}
                          className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3.5 flex flex-col gap-2.5"
                        >
                          <div className="flex items-center justify-between gap-3">
                            <div className="min-w-0">
                              <div className="flex items-center gap-2">
                                <span className="text-sm font-medium text-zinc-100">
                                  {ws.name}
                                </span>
                                {ws.read_only && (
                                  <span className="inline-flex items-center gap-1 text-[10px] font-mono px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-300 border border-amber-500/30">
                                    <Lock className="w-2.5 h-2.5" />
                                    READ-ONLY
                                  </span>
                                )}
                                {mounted && (
                                  <span className="text-[10px] font-mono px-1.5 py-0.5 rounded bg-emerald-500/15 text-emerald-300 border border-emerald-500/30">
                                    MOUNTED ({mounted.backend})
                                  </span>
                                )}
                              </div>
                              <div className="text-[11px] font-mono text-zinc-500 truncate mt-0.5">
                                Remote: {ws.remote_path}
                              </div>
                            </div>

                            <div className="flex items-center gap-2 shrink-0">
                              {mounted ? (
                                <button
                                  onClick={() => void handleUnmount(mounted.id)}
                                  className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-zinc-800 hover:bg-zinc-700 text-xs font-medium text-zinc-200 transition"
                                >
                                  <Unplug className="w-3.5 h-3.5" />
                                  Unmount
                                </button>
                              ) : (
                                <button
                                  onClick={() =>
                                    void handleMount(ws.name, ws.read_only)
                                  }
                                  className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-sky-500/15 hover:bg-sky-500/25 border border-sky-500/30 text-xs font-medium text-sky-300 transition"
                                >
                                  <HardDrive className="w-3.5 h-3.5" />
                                  Mount Locally
                                </button>
                              )}
                            </div>
                          </div>

                          {mounted && (
                            <div className="flex items-center justify-between gap-2 rounded-lg bg-zinc-900 border border-zinc-800/80 px-3 py-2 text-xs">
                              <span className="font-mono text-sky-300 truncate">
                                {mounted.mount_point}
                              </span>
                              <div className="flex items-center gap-1.5 shrink-0">
                                <button
                                  onClick={() =>
                                    void handleCopyPath(mounted.mount_point)
                                  }
                                  className="inline-flex items-center gap-1 px-2 py-1 rounded bg-zinc-800 hover:bg-zinc-700 text-[11px] text-zinc-300"
                                >
                                  {copiedPath === mounted.mount_point ? (
                                    <Check className="w-3 h-3 text-emerald-400" />
                                  ) : (
                                    <Copy className="w-3 h-3" />
                                  )}
                                  Copy Path
                                </button>
                                <button
                                  onClick={() =>
                                    isTauri() &&
                                    void invoke("open_in_file_manager", {
                                      path: mounted.mount_point,
                                    })
                                  }
                                  className="inline-flex items-center gap-1 px-2 py-1 rounded bg-zinc-800 hover:bg-zinc-700 text-[11px] text-zinc-300"
                                >
                                  <FolderOpen className="w-3 h-3" />
                                  Open
                                </button>
                              </div>
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Visually Distinct Remote Execution Panel */}
              {selected.paired && machineInfo && (
                <div className="rounded-xl border border-amber-500/30 bg-zinc-900/70 p-5 flex flex-col gap-3">
                  <div className="flex items-center justify-between">
                    <div className="flex items-center gap-2">
                      <Terminal className="w-4 h-4 text-amber-400" />
                      <h3 className="text-xs font-semibold uppercase tracking-wider text-amber-300">
                        Remote Execution on {selected.name}
                      </h3>
                    </div>
                    <span className="text-[10px] font-mono px-2 py-0.5 rounded bg-amber-500/15 text-amber-300 border border-amber-500/30">
                      RUNS REMOTELY · UNPRIVILEGED
                    </span>
                  </div>

                  <form
                    onSubmit={handleRunExec}
                    className="flex flex-col sm:flex-row gap-2"
                  >
                    <select
                      value={execWorkspace}
                      onChange={(e) => setExecWorkspace(e.target.value)}
                      className="rounded-lg bg-zinc-950 border border-zinc-800 px-3 py-2 text-xs font-mono text-zinc-200 focus:outline-none focus:border-amber-500"
                    >
                      {machineInfo.workspaces.map((w) => (
                        <option key={w.name} value={w.name}>
                          {w.name}
                        </option>
                      ))}
                    </select>
                    <input
                      value={execCommand}
                      onChange={(e) => setExecCommand(e.target.value)}
                      placeholder="git status --short"
                      className="flex-1 rounded-lg bg-zinc-950 border border-zinc-800 px-3 py-2 text-xs font-mono text-zinc-100 focus:outline-none focus:border-amber-500"
                    />
                    <button
                      type="submit"
                      disabled={execRunning}
                      className="inline-flex items-center justify-center gap-1.5 px-4 py-2 rounded-lg bg-amber-500 hover:bg-amber-400 text-xs font-semibold text-zinc-950 transition disabled:opacity-50"
                    >
                      <Play className="w-3.5 h-3.5" />
                      {execRunning ? "Running…" : "Run"}
                    </button>
                  </form>

                  {execResult && (
                    <div className="rounded-lg bg-zinc-950 border border-zinc-800 p-3 font-mono text-xs flex flex-col gap-2">
                      <div className="flex items-center justify-between text-[11px] text-zinc-500 border-b border-zinc-800/80 pb-1.5">
                        <span>exec_id: {execResult.exec_id}</span>
                        <span
                          className={
                            execResult.exit_code === 0
                              ? "text-emerald-400"
                              : "text-rose-400"
                          }
                        >
                          exit {execResult.exit_code} · {execResult.duration_ms}
                          ms
                          {execResult.timed_out ? " (timed out)" : ""}
                        </span>
                      </div>
                      {execResult.stdout && (
                        <pre className="text-zinc-200 whitespace-pre-wrap break-words max-h-48 overflow-y-auto">
                          {execResult.stdout}
                        </pre>
                      )}
                      {execResult.stderr && (
                        <pre className="text-rose-300 whitespace-pre-wrap break-words max-h-32 overflow-y-auto">
                          {execResult.stderr}
                        </pre>
                      )}
                    </div>
                  )}
                </div>
              )}
            </>
          ) : (
            <div className="rounded-xl border border-zinc-800 bg-zinc-900/50 flex-1 flex flex-col items-center justify-center text-center gap-3 py-16">
              <div className="h-12 w-12 rounded-2xl bg-zinc-800/80 border border-zinc-700/60 flex items-center justify-center text-zinc-400">
                <Cpu className="w-6 h-6" />
              </div>
              <div>
                <h2 className="text-sm font-medium text-zinc-200">
                  Select a remote machine
                </h2>
                <p className="text-xs text-zinc-500 mt-1 max-w-sm">
                  Choose a Tailscale peer or SSH host to inspect companion
                  status, pair with mTLS, mount workspaces kextlessly, or run
                  remote commands.
                </p>
              </div>
            </div>
          )}
        </section>
      </main>

      {/* Pair Machine Modal */}
      {showPairModal && selected && (
        <div className="fixed inset-0 bg-black/70 backdrop-blur-sm flex items-center justify-center p-4 z-50">
          <form
            onSubmit={handlePair}
            className="w-full max-w-md rounded-2xl border border-zinc-800 bg-zinc-900 p-5 shadow-2xl flex flex-col gap-4"
          >
            <div>
              <h3 className="text-sm font-semibold">
                Pair with {selected.name}
              </h3>
              <p className="text-xs text-zinc-400 mt-1">
                Run{" "}
                <code className="text-sky-300">
                  agentbridge-companion pair-token
                </code>{" "}
                on <span className="font-mono">{selected.primary_address}</span>{" "}
                and paste the single-use token below.
              </p>
            </div>
            <label className="flex flex-col gap-1 text-xs">
              <span className="text-zinc-400">One-Time Pairing Token</span>
              <input
                value={pairToken}
                onChange={(e) => setPairToken(e.target.value)}
                placeholder="abp_..."
                required
                className="rounded-lg bg-zinc-950 border border-zinc-800 px-3 py-2 text-zinc-100 font-mono focus:outline-none focus:border-sky-500"
              />
            </label>
            <div className="flex justify-end gap-2 pt-1">
              <button
                type="button"
                onClick={() => setShowPairModal(false)}
                className="px-3 py-1.5 rounded-lg bg-zinc-800 hover:bg-zinc-700 text-xs text-zinc-300"
              >
                Cancel
              </button>
              <button
                type="submit"
                disabled={pairing}
                className="px-3.5 py-1.5 rounded-lg bg-sky-500 hover:bg-sky-400 text-xs font-semibold text-zinc-950 disabled:opacity-50"
              >
                {pairing ? "Pairing…" : "Pair over mTLS"}
              </button>
            </div>
          </form>
        </div>
      )}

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
