import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { Download, File, LockKeyhole, Plus, ShieldCheck, Trash2 } from "lucide-react";
import { formatBytes } from "./lib/format";
import { open, save } from "@tauri-apps/plugin-dialog";
import type { Account } from "./lib/types";

type Gate = {configured:boolean; token:string|null; recovery:string|null};
type PrivateFile = [id: string, name: string, size: number | null];
type TransferProgress = { phase: string; bytes: number; total: number };
const auth = (action:string, pin="", recovery="", token="") =>
  invoke<Gate>("personal_auth",{ action,pin,recovery,token });

export default function PersonalVault({accounts,confirmAction}:{
  accounts:Account[];
  confirmAction:(options:{title:string;message:string;confirmLabel:string})=>Promise<boolean>
}) {
  const [configured,setConfigured]=useState<boolean|null>(null);
  const [token,setToken]=useState("");
  const [pin,setPin]=useState("");
  const [confirmation,setConfirmation]=useState("");
  const [reset,setReset]=useState(false);
  const [recovery,setRecovery]=useState("");
  const [backup,setBackup]=useState("");
  const [files,setFiles]=useState<PrivateFile[]>([]);
  const [progress, setProgress] = useState<TransferProgress | null>(null);
  const [busy,setBusy]=useState(false);
  const [message,setMessage]=useState("");
  const [account,setAccount]=useState("");
  const active=useRef("");
  const mounted=useRef(false);
  function lock() {
    if(active.current) void auth("lock","","",active.current).catch(()=>{});
    active.current=""; setToken(""); setFiles([]); setBackup(""); setMessage("");
  }
  useEffect(()=>{
    mounted.current=true;
    void auth("status").then(g=>setConfigured(g.configured)).catch(e=>setMessage(String(e)));
    return ()=>{mounted.current=false; if(active.current) void auth("lock","","",active.current).catch(()=>{});};
  },[]);
  useEffect(()=>{
    if(!token || busy || backup) return;
    const timer=window.setTimeout(lock,300000);
    return ()=>clearTimeout(timer);
  },[token,files,busy,backup]);
  async function run(fn:()=>Promise<void>) {
    setBusy(true); setMessage("");
    try {await fn();} catch(e){if(String(e).includes("Vault is locked")) lock(); setMessage(String(e));} finally{setBusy(false);setProgress(null);}
  }
  async function refresh(session:string) {
    const items=await invoke<PrivateFile[]>("personal_files",{token:session});
    if(active.current===session) setFiles(items);
  }
  async function unlock() {
    if((reset || !configured) && pin!==confirmation) throw Error("The PINs do not match.");
    const g=await auth(reset?"reset":configured?"unlock":"setup",pin,recovery);
    if(!g.token) return;
    if(!mounted.current){await auth("lock","","",g.token);return;}
    active.current=g.token;setToken(g.token);setBackup(g.recovery??"");setConfigured(true);
    setPin("");setConfirmation("");setRecovery("");setReset(false);await refresh(g.token);
  }
  const selectedAccount=accounts.find(item => item.id === account)?.id ?? accounts[0]?.id ?? "";
  async function transfer(action:string,id="",name="") {
    const paths = action === "add"
      ? await open({ multiple: true, directory: false })
      : action === "save" ? await save({ defaultPath: name }) : "";
    if (paths === null) return;
    if(action==="delete" && !await confirmAction({title:"Delete private file?",message:`Permanently remove ${name} from this vault and Telegram Saved Messages?`,confirmLabel:"Delete permanently"})) return;
    const channel = new Channel<TransferProgress>();
    channel.onmessage = update => { if (active.current === token) setProgress(update); };
    for (const path of Array.isArray(paths) ? paths : [paths]) {
      if (active.current !== token) break;
      setProgress(null);
      await invoke("personal_transfer",{token,action,id,path,account:selectedAccount,progress:channel});
      await refresh(token);
    }
  }
  return <section className="content-page personal-vault">
    <header className="page-title"><div><h1>Personal Vault</h1>
      <p>{token ? "Files are encrypted before they’re sent to Telegram. The file list stays on this device." : "Unlock with your Personal Vault PIN."}</p></div>
      {token && !backup && <button className="button ghost" onClick={lock}><LockKeyhole size={16} /> Lock vault</button>}
    </header>
    {token ? <>
      {backup ? <div className="settings-card"><h3>Save your Personal Vault recovery key</h3><p>Keep this one-time key somewhere private. You need it to reset a forgotten PIN.</p><code>{backup}</code><button className="button primary" onClick={()=>setBackup("")}>I saved the key</button></div> :
      <div className="panel">
        <div className="panel-head personal-toolbar"><h3>Private files <small>{files.length}</small></h3>
          <div className="page-tools"><select className="compact-select" aria-label="Telegram account" value={selectedAccount} disabled={busy} onChange={e=>setAccount(e.target.value)}>
            {!accounts.length && <option value="">No connected account</option>}
            {accounts.map(a=><option key={a.id} value={a.id}>{a.name}</option>)}
          </select>
          <button className="button primary" disabled={busy || !selectedAccount} onClick={()=>run(()=>transfer("add"))}><Plus size={16} /> Add files</button></div>
        </div>
        {progress && <div className="personal-progress" role="status"><span>{progress.phase} · {formatBytes(progress.bytes)} of {formatBytes(progress.total)}</span><progress value={progress.bytes} max={Math.max(1, progress.total)} /></div>}
        {files.length===0 && <div className="empty-state"><div className="empty-cloud"><ShieldCheck /></div><h3>No private files yet</h3><p>{selectedAccount ? "Add files to start using your Personal Vault." : "Connect a Telegram account to add files."}</p></div>}
        {files.map(([id,name,size])=><div className="personal-file" key={id}><span className="small-file-icon"><File size={19} /></span><span className="personal-file-name"><strong title={name}>{name}</strong>{size !== null && <small>{formatBytes(size)}</small>}</span>
          <div className="page-tools"><button className="button ghost compact" disabled={busy} onClick={()=>run(()=>transfer("save",id,name))}><Download size={15} /> Save copy</button><button className="icon-button danger" disabled={busy} title="Delete private file" aria-label={`Delete ${name}`} onClick={()=>run(()=>transfer("delete",id,name))}><Trash2 size={16} /></button></div></div>)}
      </div>}
    </> : configured!==null && <form className="settings-card lock-settings personal-gate" onSubmit={e=>{e.preventDefault();void run(unlock);}}>
      <div className="empty-cloud"><LockKeyhole /></div>
      <h3>{reset?"Reset your PIN":configured?"Unlock Personal Vault":"Create your Personal Vault"}</h3>
      {reset && <label className="field">Personal Vault recovery key<input required type="password" value={recovery} onChange={e=>setRecovery(e.target.value)}/></label>}
      <label className="field">{reset || !configured?"New PIN (8–16 digits)":"PIN"}<input autoFocus required type="password" inputMode="numeric" pattern="[0-9]{8,16}" maxLength={16} value={pin} onChange={e=>setPin(e.target.value)}/></label>
      {(reset || !configured) && <label className="field">Confirm PIN<input required type="password" inputMode="numeric" value={confirmation} onChange={e=>setConfirmation(e.target.value)}/></label>}
      <button className="button primary" disabled={busy}>{reset?"Reset PIN":configured?"Unlock":"Create vault"}</button>
      {configured && <button className="button ghost" type="button" disabled={busy} onClick={()=>{setReset(!reset);setPin("");setConfirmation("");setRecovery("");setMessage("");}}>{reset?"Back to unlock":"Forgot PIN?"}</button>}
    </form>}
    {busy && <p role="status">Working…</p>}{message && <p role="alert">{message}</p>}
  </section>;
}
