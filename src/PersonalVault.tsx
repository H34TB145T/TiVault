import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import type { Account } from "./lib/types";

type Gate = {configured:boolean; token:string|null; recovery:string|null};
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
  const [files,setFiles]=useState<[string,string][]>([]);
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
    if(!token) return;
    const timer=window.setTimeout(lock,300000);
    return ()=>clearTimeout(timer);
  },[token,files]);
  async function run(fn:()=>Promise<void>) {
    setBusy(true); setMessage("");
    try {await fn();} catch(e){if(String(e).includes("Vault is locked")) lock(); setMessage(String(e));} finally{setBusy(false);}
  }
  async function refresh(session:string) {
    const items=await invoke<[string,string][]>("personal_files",{token:session});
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
  const selectedAccount=account || accounts[0]?.id || "";
  async function transfer(action:string,id="",name="") {
    let path:string|null="";
    if(action==="add") path=await open({multiple:false,directory:false});
    if(action==="save") path=await save({defaultPath:name});
    if(path===null) return;
    if(action==="delete" && !await confirmAction({title:"Delete private file?",message:`Permanently remove ${name} from this vault and Telegram Saved Messages?`,confirmLabel:"Delete permanently"})) return;
    await invoke("personal_transfer",{token,action,id,path,account:selectedAccount});
    await refresh(token);
  }
  return <section className="content-page"><h1>Personal Vault</h1>
    {token ? <><button className="button ghost" onClick={lock}>Lock vault</button>
      {backup ? <div className="settings-card"><h3>Save your Personal Vault recovery key</h3><p>Keep this one-time key somewhere private. You need it to reset a forgotten PIN.</p><code>{backup}</code><button className="button primary" onClick={()=>setBackup("")}>I saved the key</button></div> :
      <><p>Files are encrypted in Saved Messages. This device keeps the private file list. Maximum file size is 64 MiB.</p>
      <label>Telegram account <select value={selectedAccount} onChange={e=>setAccount(e.target.value)}>{accounts.map(a=><option key={a.id} value={a.id}>{a.name}</option>)}</select></label>
      <button className="button primary" disabled={busy || !selectedAccount} onClick={()=>run(()=>transfer("add"))}>Add private file</button>
      {files.length===0 && <p>Your Personal Vault is empty.</p>}
      {files.map(([id,name])=><div className="setting-row" key={id}><strong>{name}</strong><button className="button ghost" disabled={busy} onClick={()=>run(()=>transfer("save",id,name))}>Save copy</button><button className="button danger" disabled={busy} onClick={()=>run(()=>transfer("delete",id,name))}>Delete</button></div>)}</>}
    </> : configured!==null && <form className="settings-card lock-settings" onSubmit={e=>{e.preventDefault();void run(unlock);}}>
      <h3>{reset?"Reset your PIN":configured?"Unlock Personal Vault":"Create your Personal Vault"}</h3>
      {reset && <label className="field">Personal Vault recovery key<input required type="password" value={recovery} onChange={e=>setRecovery(e.target.value)}/></label>}
      <label className="field">{reset || !configured?"New PIN (8–16 digits)":"PIN"}<input required type="password" inputMode="numeric" pattern="[0-9]{8,16}" maxLength={16} value={pin} onChange={e=>setPin(e.target.value)}/></label>
      {(reset || !configured) && <label className="field">Confirm PIN<input required type="password" inputMode="numeric" value={confirmation} onChange={e=>setConfirmation(e.target.value)}/></label>}
      <button className="button primary" disabled={busy}>{reset?"Reset PIN":configured?"Unlock":"Create vault"}</button>
      {configured && <button className="button ghost" type="button" disabled={busy} onClick={()=>{setReset(!reset);setPin("");setConfirmation("");setRecovery("");setMessage("");}}>{reset?"Back to unlock":"Forgot PIN?"}</button>}
    </form>}
    {busy && <p role="status">Working…</p>}{message && <p role="alert">{message}</p>}
  </section>;
}
