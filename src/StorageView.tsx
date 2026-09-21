import { useEffect, useState } from "react";
import { Cloud, HardDrive, RefreshCw, KeyRound, Trash2 } from "lucide-react";
import { api } from "./lib/api";
import { formatBytes } from "./lib/format";
import type { Dashboard, StorageReport, SyncStatus } from "./lib/types";

export default function StorageView({ data, onRefresh, onCacheCleared }: { data: Dashboard; onRefresh: () => void; onCacheCleared: () => void }) {
  const [storage, setStorage] = useState<StorageReport | null>(null);
  const [statuses, setStatuses] = useState<SyncStatus[]>([]);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const [account, setAccount] = useState(data.accounts[0]?.id ?? "");
  const [key, setKey] = useState("");
  const [exported, setExported] = useState("");
  useEffect(() => {
    let alive = true;
    let timer = 0;
    const load = async () => {
      try {
        const [report, sync] = await Promise.all([api.storageReport(), api.syncStatus()]);
        if (alive) { setStorage(report); setStatuses(sync); }
      } catch (cause) { if (alive) setError(String(cause)); }
      if (alive) timer = window.setTimeout(load, 10000);
    };
    void load();
    return () => { alive = false; window.clearTimeout(timer); };
  }, []);
  const run = async (name: string, task: () => Promise<void>) => {
    setBusy(name); setError(""); setNotice("");
    try { await task(); setStorage(await api.storageReport()); setStatuses(await api.syncStatus()); onRefresh(); }
    catch (cause) { setError(String(cause)); }
    finally { setBusy(""); }
  };
  return <div className="content-page storage-page">
    <div className="page-title"><div><span className="eyebrow">SPACE & DEVICES</span><h1>Storage & sync</h1><p>Know what uses space on this device and keep your Telegram vault in sync.</p></div></div>
    {error && <div className="notice danger" role="alert">{error}</div>}
    {notice && <div className="notice" role="status">{notice}</div>}
    <div className="storage-cards">
      <section className="panel storage-card"><Cloud /><h3>Telegram vault</h3><strong className="storage-number">{formatBytes(storage?.cloudBytes ?? data.storedBytes)}</strong><p>Logical file size in your catalogue. Copies can share the same Telegram chunks.</p><small>{formatBytes(storage?.recycleBinBytes ?? 0)} in the Recycle Bin</small></section>
      <section className="panel storage-card"><HardDrive /><h3>Free on this device</h3><strong className="storage-number">{storage ? formatBytes(storage.diskFreeBytes) : "Checking…"}</strong>{storage && <><progress aria-label="Disk space used" max={storage.diskTotalBytes || 1} value={storage.diskTotalBytes - storage.diskFreeBytes} /><p>Of {formatBytes(storage.diskTotalBytes)} on the volume used by TiVault.</p></>}</section>
    </div>
    <section className="panel storage-card"><h3>TiVault on this device</h3><dl className="storage-breakdown">
      <div><dt>Preview and profile cache</dt><dd>{storage ? formatBytes(storage.previewBytes) : "…"}</dd></div>
      <div><dt>Temporary transfer chunks</dt><dd>{storage ? formatBytes(storage.temporaryBytes) : "…"}</dd></div>
      <div><dt>Browser upload staging</dt><dd>{storage ? formatBytes(storage.stagingBytes) : "…"}</dd></div>
      <div><dt>Catalogue and Telegram sessions</dt><dd>{storage ? formatBytes(storage.applicationBytes) : "…"}</dd></div>
      <div><dt>Space reserved for running uploads</dt><dd>{storage ? formatBytes(storage.reservedUploadBytes) : "…"}</dd></div>
    </dl><p>Original files and completed downloads in your Downloads folder are not included. Reserved space is an estimate, not extra files on disk.</p>
      <div className="storage-actions"><label className="field"><span>Total local cache ceiling</span><select value={Math.round(data.cacheLimit / 1024 ** 3)} disabled={!!busy} onChange={e => void run("limit", async () => { await api.updateSettings({ cacheLimitGb: Number(e.target.value) }); setNotice("Cache ceiling updated. Existing data is never silently deleted; use Clear cache now when you want to reclaim preview space."); })}>{[1,2,5,10,25].map(n => <option key={n} value={n}>{n} GiB</option>)}</select></label><button className="button ghost" disabled={!!busy} onClick={() => void run("clear", async () => { const bytes = await api.clearPreviewCache(); onCacheCleared(); setNotice(`Cleared ${formatBytes(bytes)} of preview and profile cache.`); })}><Trash2 size={16} /> Clear cache now</button></div>
    </section>
    <section className="panel storage-card"><h3>Automatic cross-device sync</h3><p>While TiVault is open and unlocked, connected accounts sync about every 30 seconds. First-time scans work through Saved Messages in batches and resume after restarting. File content downloads only when you open or download it.</p>
      <div className="sync-accounts">{data.accounts.map(a => { const s = statuses.find(s => s.accountId === a.id); return <div className="sync-account" key={a.id}><div><strong>{a.name}</strong><p role="status">{!a.connected ? "Disconnected" : s?.message ?? "Waiting to sync"}</p>{s && <small>{s.scannedMessages.toLocaleString()} messages checked · {s.pending} pending{ s.lastSyncedAt ? ` · Last synced ${new Date(s.lastSyncedAt).toLocaleString()}` : ""}</small>}</div><button className="button ghost" disabled={!!busy || !a.connected || s?.running} onClick={() => void run(a.id, async () => { await api.syncAccount(a.id); })}><RefreshCw size={16} className={s?.running ? "spin" : ""} /> Sync now</button></div>; })}</div>
      {!data.accounts.length && <p>Connect a Telegram account to start syncing.</p>}
    </section>
    <section className="panel storage-card"><h3><KeyRound size={18} /> Connect encrypted files from another device</h3><p>On an already working device, choose Show account sync key. On this device, connect the same Telegram account and paste that key below. The linked key is encrypted locally and protects new uploads for that account. Each device’s own recovery key is preserved.</p>
      <label className="field"><span>Telegram account</span><select value={account} onChange={e => setAccount(e.target.value)}>{data.accounts.map(a => <option value={a.id} key={a.id}>{a.name}</option>)}</select></label>
      <label className="field"><span>Recovery key from the original device</span><input type="password" autoComplete="off" value={key} onChange={e => setKey(e.target.value)} placeholder="Paste your recovery key" /></label>
      <div className="storage-actions"><button className="button primary" disabled={!!busy || !account || !key.trim()} onClick={() => void run("key", async () => { await api.linkSyncKey(account, key); setKey(""); setNotice("Key connected. Sync will retry encrypted files automatically; only a matching key can unlock them."); })}>Connect recovery key</button><button className="button ghost" disabled={!!busy || !account} onClick={() => void run("export", async () => { setExported(await api.exportAccountSyncKey(account)); })}>Show account sync key</button></div>
      {exported && <div className="notice warning"><div><p>Keep this key private. Anyone with the key and your encrypted files can read them.</p><code className="recovery-export">{exported}</code><button className="text-button" onClick={() => setExported("")}>Hide key</button></div></div>}
      <p>Concurrent changes to the same field use the latest Telegram message. Permanently deleted file IDs stay deleted on all devices. Run the latest TiVault on every device to sync deletions.</p>
    </section>
  </div>;
}
