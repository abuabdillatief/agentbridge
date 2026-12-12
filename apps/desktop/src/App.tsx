export default function App() {
  return (
    <div className="min-h-screen bg-zinc-950 text-zinc-100 flex items-center justify-center p-8">
      <div className="max-w-lg w-full rounded-2xl border border-zinc-800 bg-zinc-900/70 p-6 shadow-xl">
        <div className="flex items-center gap-3">
          <div className="h-9 w-9 rounded-lg bg-sky-500/15 border border-sky-500/30 flex items-center justify-center text-sky-400 font-mono text-sm font-semibold">
            AB
          </div>
          <div>
            <h1 className="text-lg font-semibold tracking-tight">AgentBridge</h1>
            <p className="text-xs text-zinc-400">
              Kextless remote workspace mounts &amp; remote execution
            </p>
          </div>
        </div>
      </div>
    </div>
  );
}
