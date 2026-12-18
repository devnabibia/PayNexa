import React, { useEffect, useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import { Activity, ArrowDownLeft, ArrowUpRight, Bell, ChevronDown, CircleHelp, Command, CreditCard, FileText, Gauge, KeyRound, Layers3, LogOut, Plus, RefreshCw, Search, Settings2, ShieldCheck, WalletCards, Webhook } from "lucide-react";
import "./styles.css";

type Payment = { id: string; amount: number; currency: string; status: string; provider?: string; reference?: string; created_at?: number; reconciliation?: string };
type Invoice = { id: string; reference: string; amount: number; paid: number; status: string; customer: string };
type Provider = { id: string; up: boolean };
const API = import.meta.env.VITE_API_URL || (import.meta.env.VITE_API_HOST ? `https://${import.meta.env.VITE_API_HOST}` : "http://localhost:8080");
const money = (n: number) => new Intl.NumberFormat("en-KE", { style: "currency", currency: "KES", maximumFractionDigits: 0 }).format(n / 100);
function App() {
  const [key, setKey] = useState(localStorage.getItem("paynexa_key") || "");
  const [orgName, setOrgName] = useState("");
  const [org, setOrg] = useState(localStorage.getItem("paynexa_org") || "");
  const [tab, setTab] = useState("Overview");
  const [payments, setPayments] = useState<Payment[]>([]);
  const [invoices, setInvoices] = useState<Invoice[]>([]);
  const [providers, setProviders] = useState<Provider[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [showKey, setShowKey] = useState(false);
  const headers = useMemo(() => ({ Authorization: `Bearer ${key}`, "Content-Type": "application/json" }), [key]);
  async function request(path: string, init: RequestInit = {}) {
    const response = await fetch(API + path, { ...init, headers: { ...headers, ...(init.headers || {}) } });
    const body = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(body.error || `Request failed (${response.status})`);
    return body;
  }
  async function refresh() {
    if (!key) return;
    setBusy(true); setError("");
    try {
      const [p, i, v] = await Promise.all([request("/v1/payments"), request("/v1/invoices"), request("/v1/providers")]);
      setPayments(p); setInvoices(i); setProviders(v);
    } catch (e) { setError(e instanceof Error ? e.message : "Unable to load account data"); }
    finally { setBusy(false); }
  }
  useEffect(() => { void refresh(); }, [key]);
  async function createAccount(e: React.FormEvent) {
    e.preventDefault(); setBusy(true); setError("");
    try {
      const data = await request("/v1/organizations", { method: "POST", body: JSON.stringify({ name: orgName }) });
      setKey(data.api_key); setOrg(data.org_id); localStorage.setItem("paynexa_key", data.api_key); localStorage.setItem("paynexa_org", data.org_id);
      setNotice("Account created. Copy and store your API key securely; it is only shown once.");
      setShowKey(true);
    } catch (e) { setError(e instanceof Error ? e.message : "Account setup failed"); }
    finally { setBusy(false); }
  }
  function signOut() { localStorage.removeItem("paynexa_key"); localStorage.removeItem("paynexa_org"); setKey(""); setOrg(""); setPayments([]); setInvoices([]); }
  const succeeded = payments.filter(p => p.status === "succeeded");
  const volume = succeeded.reduce((sum, p) => sum + p.amount, 0);
  const pending = payments.filter(p => p.reconciliation === "pending" || p.reconciliation === "unmatched").length;
  const nav = [{ name: "Overview", icon: Gauge }, { name: "Payments", icon: CreditCard }, { name: "Invoices", icon: FileText }, { name: "Providers", icon: Layers3 }, { name: "Reconciliation", icon: Activity }, { name: "API keys", icon: KeyRound }, { name: "Webhooks", icon: Webhook }];
  if (!key) return <main className="setup"><div className="setup-card"><div className="brand-mark">N</div><p className="eyebrow">NABIBIA SYSTEMS PRESENTS</p><h1>Move money.<br/><span>Without the complexity.</span></h1><p className="muted">Create your PayNexa sandbox workspace to explore payment orchestration and reconciliation.</p><form onSubmit={createAccount}><label>Business or organisation name</label><input required minLength={2} value={orgName} onChange={e=>setOrgName(e.target.value)} placeholder="e.g. Acme SACCO"/><button className="primary full" disabled={busy}>{busy ? "Creating workspace…" : "Create sandbox workspace"} <ArrowUpRight size={17}/></button></form>{error && <p className="error">{error}</p>}<p className="fine">Sandbox environment · No real money is moved</p></div></main>;
  return <div className="shell"><aside className="sidebar"><div className="brand"><div className="brand-mark">N</div><div><strong>paynexa</strong><small>PAYMENTS INFRASTRUCTURE</small></div></div><div className="workspace"><div className="avatar">P</div><div><strong>{org || "Your workspace"}</strong><small>Sandbox environment</small></div><ChevronDown size={15}/></div><p className="nav-label">WORKSPACE</p><nav>{nav.map(item=><button key={item.name} className={tab===item.name?"nav-item active":"nav-item"} onClick={()=>setTab(item.name)}><item.icon size={17}/>{item.name}{item.name==="Webhooks"&&<span className="soon">SOON</span>}</button>)}</nav><div className="sidebar-bottom"><div className="help"><CircleHelp size={17}/><span>Developer support<small>API guides & resources</small></span></div><button className="nav-item" onClick={signOut}><LogOut size={17}/>Sign out</button><div className="profile"><div className="avatar">DN</div><span><strong>Nabibia Systems</strong><small>Account owner</small></span><Settings2 size={16}/></div></div></aside><main className="main"><header className="topbar"><div className="crumb">Workspace <span>/</span> <strong>{tab}</strong></div><div className="top-actions"><span className="env"><i/>SANDBOX</span><button className="icon-btn" title="Notifications"><Bell size={18}/></button><div className="user-avatar">DN</div></div></header><section className="content"><div className="page-head"><div><p className="eyebrow">PAYNEXA / {tab.toUpperCase()}</p><h1>{tab==="Overview"?"Good evening.":tab}</h1><p className="muted">{tab==="Overview"?"Here's what's happening across your payment operations.":"Monitor and manage your payment operations."}</p></div><button className="secondary" onClick={()=>void refresh()} disabled={busy}><RefreshCw size={15} className={busy?"spin":""}/> Refresh</button></div>{error&&<div className="alert">{error}</div>}{notice&&<div className="notice">{notice}{showKey&&<div className="key-reveal"><code>{key}</code><button onClick={()=>navigator.clipboard.writeText(key)}>Copy key</button><button onClick={()=>setShowKey(false)}>Hide</button></div>}</div>}
{tab==="Overview"&&<><div className="stats"><Stat label="Total processed" value={money(volume)} change="Successful payments" icon={WalletCards}/><Stat label="Payments" value={String(payments.length)} change={`${succeeded.length} successful`} icon={ArrowDownLeft}/><Stat label="Invoices" value={String(invoices.length)} change={`${invoices.filter(i=>i.status==="paid").length} paid`} icon={FileText}/><Stat label="Needs review" value={String(pending)} change="Unmatched or pending" icon={ShieldCheck}/></div><div className="grid-two"><section className="panel"><div className="panel-head"><div><h2>Payment activity</h2><p>Recent transactions across providers</p></div><button className="text-btn" onClick={()=>setTab("Payments")}>View all <ArrowUpRight size={14}/></button></div><PaymentTable rows={payments.slice(0,6)}/></section><section className="panel"><div className="panel-head"><div><h2>Provider status</h2><p>Connection availability</p></div><span className="live"><i/>LIVE</span></div>{providers.map(p=><div className="provider-row" key={p.id}><div className="provider-logo">{p.id.slice(0,1).toUpperCase()}</div><div><strong>{p.id==="mpesa"?"M-Pesa":p.id==="airtel"?"Airtel Money":"Card payments"}</strong><small>{p.id} adapter</small></div><span className={p.up?"status good":"status bad"}>{p.up?"Available":"Unavailable"}</span></div>)}<div className="provider-foot">Provider adapters currently run in deterministic sandbox mode.</div></section></div><section className="panel"><div className="panel-head"><div><h2>Recent invoices</h2><p>Invoice collection and settlement status</p></div><button className="text-btn" onClick={()=>setTab("Invoices")}>View invoices <ArrowUpRight size={14}/></button></div><InvoiceTable rows={invoices.slice(0,5)}/></section></>}
{tab==="Payments"&&<section className="panel"><div className="panel-head"><div><h2>All payments</h2><p>Payment attempts and normalized status</p></div></div><PaymentTable rows={payments}/></section>}
{tab==="Invoices"&&<Invoices invoices={invoices} request={request} refresh={refresh}/>}
{tab==="Providers"&&<section className="panel"><div className="panel-head"><div><h2>Payment providers</h2><p>Sandbox adapters and availability</p></div></div>{providers.map(p=><div className="provider-row" key={p.id}><div className="provider-logo">{p.id[0].toUpperCase()}</div><div><strong>{p.id}</strong><small>Deterministic sandbox adapter</small></div><span className={p.up?"status good":"status bad"}>{p.up?"Available":"Unavailable"}</span></div>)}</section>}
{tab==="Reconciliation"&&<section className="panel"><div className="panel-head"><div><h2>Reconciliation queue</h2><p>Payments matched against invoice references</p></div><button className="secondary" onClick={async()=>{await request("/v1/reconciliation/run",{method:"POST"});await refresh();}}><RefreshCw size={15}/> Run reconciliation</button></div><PaymentTable rows={payments.filter(p=>p.reconciliation!=="matched")}/></section>}
{tab==="API keys"&&<section className="panel"><div className="panel-head"><div><h2>API credentials</h2><p>Use this key to authenticate API requests</p></div></div><div className="key-reveal"><code>{key}</code><button onClick={()=>navigator.clipboard.writeText(key)}>Copy key</button></div><p className="muted">This prototype stores the sandbox key in this browser. Production key rotation and revocation controls are not yet implemented.</p></section>}
{tab==="Webhooks"&&<section className="panel empty"><Webhook size={28}/><h2>Webhook delivery is being built</h2><p>Event records and signatures are generated by the API, but outbound delivery, retries and endpoint management are not implemented yet.</p></section>}
<footer>PayNexa · Developed by Nabibia Systems <span>Built for dependable payment operations</span></footer></section></main></div>;
}
function Stat({label,value,change,icon:Icon}:{label:string;value:string;change:string;icon:React.ElementType}){return <div className="stat"><div className="stat-top"><span>{label}</span><Icon size={18}/></div><strong>{value}</strong><small>{change}</small></div>}
function PaymentTable({rows}:{rows:Payment[]}){return <div className="table-wrap"><table><thead><tr><th>PAYMENT</th><th>REFERENCE</th><th>PROVIDER</th><th>AMOUNT</th><th>STATUS</th></tr></thead><tbody>{rows.map(p=><tr key={p.id}><td><strong>{p.id}</strong><small>{p.created_at?new Date(p.created_at*1000).toLocaleString():"—"}</small></td><td>{p.reference||"—"}</td><td>{p.provider||"—"}</td><td className="amount">{money(p.amount)}</td><td><span className={`pill ${p.status==="succeeded"?"success":"failed"}`}>{p.status}</span></td></tr>)}{!rows.length&&<tr><td colSpan={5} className="empty-cell">No payments yet. Your payment activity will appear here.</td></tr>}</tbody></table></div>}
function InvoiceTable({rows}:{rows:Invoice[]}){return <div className="table-wrap"><table><thead><tr><th>INVOICE</th><th>CUSTOMER</th><th>AMOUNT</th><th>PAID</th><th>STATUS</th></tr></thead><tbody>{rows.map(i=><tr key={i.id}><td><strong>{i.reference}</strong></td><td>{i.customer||"—"}</td><td>{money(i.amount)}</td><td>{money(i.paid)}</td><td><span className="pill success">{i.status}</span></td></tr>)}{!rows.length&&<tr><td colSpan={5} className="empty-cell">No invoices created yet.</td></tr>}</tbody></table></div>}
function Invoices({invoices,request,refresh}:{invoices:Invoice[];request:(path:string,init?:RequestInit)=>Promise<any>;refresh:()=>Promise<void>}){const [open,setOpen]=useState(false),[reference,setReference]=useState(""),[amount,setAmount]=useState(""),[customer,setCustomer]=useState(""),[error,setError]=useState("");async function submit(e:React.FormEvent){e.preventDefault();setError("");try{await request("/v1/invoices",{method:"POST",body:JSON.stringify({reference,amount:Math.round(Number(amount)*100),customer})});setOpen(false);setReference("");setAmount("");setCustomer("");await refresh();}catch(e){setError(e instanceof Error?e.message:"Could not create invoice");}}return <section className="panel"><div className="panel-head"><div><h2>Invoices</h2><p>Create invoices and track payment reconciliation</p></div><button className="primary" onClick={()=>setOpen(!open)}><Plus size={15}/> New invoice</button></div>{open&&<form className="invoice-form" onSubmit={submit}><label>Invoice reference<input required value={reference} onChange={e=>setReference(e.target.value)} placeholder="INV-1001"/></label><label>Customer<input value={customer} onChange={e=>setCustomer(e.target.value)} placeholder="Customer name"/></label><label>Amount (KES)<input required type="number" min="1" step="0.01" value={amount} onChange={e=>setAmount(e.target.value)} placeholder="2500.00"/></label><button className="primary">Create invoice</button>{error&&<span className="error">{error}</span>}</form>}<InvoiceTable rows={invoices}/></section>}
createRoot(document.getElementById("root")!).render(<React.StrictMode><App/></React.StrictMode>);